//! 公會聚合領域模型
//!
//! 定義公會、成員、公會石、職位與權限的型別安全表示。此處不涉及 SQL，
//! 資料庫映射由 `sqlite_guild_store` 負責；ECS／網路層不得直接操作公會表格。

use std::num::NonZeroUsize;

use crate::persistence::{PersistenceError, PersistenceResult};

/// 公會名稱長度上限（對齊 ServUO Guild 名稱限制）
pub const MAX_GUILD_NAME_LEN: usize = 40;

/// 公會名稱縮寫長度上限
pub const MAX_GUILD_ABBREVIATION_LEN: usize = 40;

/// 公會成員上限
///
/// ServUO 未定義固定成員上限，故由呼叫端明確注入；`0` 為非法值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GuildMembershipLimit(NonZeroUsize);

impl GuildMembershipLimit {
    /// 建立成員上限，`0` 會被拒絕
    pub fn new(limit: usize) -> PersistenceResult<Self> {
        NonZeroUsize::new(limit)
            .map(Self)
            .ok_or_else(|| PersistenceError::validation("公會成員上限", "成員上限必須大於 0"))
    }

    /// 取得上限數值
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

/// 公會識別碼（資料庫主鍵）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GuildId(i64);

impl GuildId {
    /// 尚未存入資料庫的公會識別碼
    pub const UNSAVED: Self = Self(0);

    /// 建立公會識別碼（必須為非負整數）
    pub fn new(value: i64) -> PersistenceResult<Self> {
        if value < 0 {
            return Err(PersistenceError::validation(
                "公會識別碼",
                &format!("公會識別碼不可為負數: {}", value),
            ));
        }

        Ok(Self(value))
    }

    /// 取得原始整數值
    pub const fn value(self) -> i64 {
        self.0
    }

    /// 是否尚未持久化
    pub const fn is_unsaved(self) -> bool {
        self.0 == Self::UNSAVED.0
    }
}

/// 公會職位（沿用 ServUO 五階）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GuildRank {
    /// 浪人（尚未正式入會）
    Ronin,
    /// 成員
    Member,
    /// 幹部（ServUO 亦稱 Emissary）
    Officer,
    /// 戰帥
    Warlord,
    /// 會長
    Leader,
}

impl GuildRank {
    /// 所有職位（由低至高）
    pub const ALL: [Self; 5] = [
        Self::Ronin,
        Self::Member,
        Self::Officer,
        Self::Warlord,
        Self::Leader,
    ];

    /// 職位數量
    pub const COUNT: usize = Self::ALL.len();

    /// 職位在權限表中的索引
    pub const fn index(self) -> usize {
        match self {
            Self::Ronin => 0,
            Self::Member => 1,
            Self::Officer => 2,
            Self::Warlord => 3,
            Self::Leader => 4,
        }
    }

    /// 資料庫儲存值
    pub const fn as_i64(self) -> i64 {
        self.index() as i64
    }

    /// 穩定的字串表示
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ronin => "Ronin",
            Self::Member => "Member",
            Self::Officer => "Officer",
            Self::Warlord => "Warlord",
            Self::Leader => "Leader",
        }
    }

    /// 由資料庫整數還原，非法值回傳錯誤
    pub fn from_i64(value: i64) -> PersistenceResult<Self> {
        match value {
            0 => Ok(Self::Ronin),
            1 => Ok(Self::Member),
            2 => Ok(Self::Officer),
            3 => Ok(Self::Warlord),
            4 => Ok(Self::Leader),
            other => Err(PersistenceError::validation(
                "公會職位",
                &format!("非法的職位代碼: {}", other),
            )),
        }
    }

    /// 由字串還原（接受 ServUO 的 Emissary 別名）
    pub fn from_str(value: &str) -> PersistenceResult<Self> {
        match value {
            "Ronin" => Ok(Self::Ronin),
            "Member" => Ok(Self::Member),
            "Officer" | "Emissary" => Ok(Self::Officer),
            "Warlord" => Ok(Self::Warlord),
            "Leader" => Ok(Self::Leader),
            other => Err(PersistenceError::validation(
                "公會職位",
                &format!("非法的職位名稱: {}", other),
            )),
        }
    }
}

/// 公會權限位元集合（型別安全 bitset）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuildPermissions(u16);

impl GuildPermissions {
    /// 無任何權限
    pub const NONE: Self = Self(0);
    /// 邀請成員
    pub const INVITE: Self = Self(1 << 0);
    /// 存取公會倉庫物品
    pub const ACCESS_GUILD_ITEMS: Self = Self(1 << 1);
    /// 移除最低階成員
    pub const REMOVE_LOWEST_RANK: Self = Self(1 << 2);
    /// 開除成員
    pub const KICK_MEMBERS: Self = Self(1 << 3);
    /// 升遷／降級成員
    pub const PROMOTE_DEMOTE: Self = Self(1 << 4);
    /// 管理戰爭狀態
    pub const MANAGE_WAR: Self = Self(1 << 5);
    /// 管理同盟
    pub const MANAGE_ALLIANCES: Self = Self(1 << 6);
    /// 設定公會稱號
    pub const SET_GUILD_TITLE: Self = Self(1 << 7);
    /// 參與公會投票
    pub const VOTE: Self = Self(1 << 8);

    /// 合法位元遮罩
    pub const VALID_BITS: u16 = (1 << 9) - 1;

    /// 全部權限
    pub const ALL: Self = Self(Self::VALID_BITS);

    /// 由原始位元還原，未知位元會被拒絕
    pub fn from_bits(bits: u16) -> PersistenceResult<Self> {
        if bits & !Self::VALID_BITS != 0 {
            return Err(PersistenceError::validation(
                "公會權限",
                &format!("包含未知的權限位元: {}", bits),
            ));
        }

        Ok(Self(bits))
    }

    /// 取得原始位元
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// 是否包含指定權限（`other` 的全部位元皆須存在）
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// 聯集
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// 差集
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// 是否為單一權限位元
    pub const fn is_single_bit(self) -> bool {
        self.0.count_ones() == 1
    }
}

impl std::ops::BitOr for GuildPermissions {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

/// 單一權限的別名（與 `GuildPermissions` 相同型別）
pub type GuildPermission = GuildPermissions;

/// ServUO `RankFlags` 預設權限矩陣
pub const fn default_rank_permissions(rank: GuildRank) -> GuildPermissions {
    match rank {
        GuildRank::Ronin => GuildPermissions::NONE,
        GuildRank::Member => GuildPermissions::INVITE
            .union(GuildPermissions::ACCESS_GUILD_ITEMS)
            .union(GuildPermissions::VOTE),
        GuildRank::Officer => GuildPermissions::REMOVE_LOWEST_RANK
            .union(GuildPermissions::KICK_MEMBERS)
            .union(GuildPermissions::PROMOTE_DEMOTE)
            .union(GuildPermissions::SET_GUILD_TITLE)
            .union(GuildPermissions::VOTE),
        GuildRank::Warlord => GuildPermissions::MANAGE_WAR
            .union(GuildPermissions::MANAGE_ALLIANCES)
            .union(GuildPermissions::ACCESS_GUILD_ITEMS)
            .union(GuildPermissions::VOTE),
        GuildRank::Leader => GuildPermissions::ALL,
    }
}

/// 公會成員
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuildMember {
    player_serial: u32,
    rank: GuildRank,
}

impl GuildMember {
    /// 建立成員
    pub const fn new(player_serial: u32, rank: GuildRank) -> Self {
        Self {
            player_serial,
            rank,
        }
    }

    /// 玩家序號
    pub const fn player_serial(self) -> u32 {
        self.player_serial
    }

    /// 目前職位
    pub const fn rank(self) -> GuildRank {
        self.rank
    }
}

/// 公會石
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guildstone {
    item_serial: u32,
    map_id: u32,
    x: u16,
    y: u16,
    z: i8,
}

impl Guildstone {
    /// 建立公會石
    pub const fn new(item_serial: u32, map_id: u32, x: u16, y: u16, z: i8) -> Self {
        Self {
            item_serial,
            map_id,
            x,
            y,
            z,
        }
    }

    /// 公會石物品序號
    pub const fn item_serial(self) -> u32 {
        self.item_serial
    }

    /// 所在地圖
    pub const fn map_id(self) -> u32 {
        self.map_id
    }

    /// X 座標
    pub const fn x(self) -> u16 {
        self.x
    }

    /// Y 座標
    pub const fn y(self) -> u16 {
        self.y
    }

    /// Z 座標
    pub const fn z(self) -> i8 {
        self.z
    }
}

/// 公會聚合根
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guild {
    id: GuildId,
    name: String,
    abbreviation: String,
    leader_serial: u32,
    member_limit: GuildMembershipLimit,
    members: Vec<GuildMember>,
    rank_permissions: [GuildPermissions; GuildRank::COUNT],
    guildstone: Option<Guildstone>,
}

impl Guild {
    /// 建立新公會（尚未持久化），創辦人自動成為會長
    pub fn create(
        name: &str,
        abbreviation: &str,
        founder_serial: u32,
        member_limit: GuildMembershipLimit,
        guildstone: Guildstone,
    ) -> PersistenceResult<Self> {
        let name = validate_name(name)?;
        let abbreviation = validate_abbreviation(abbreviation)?;
        let rank_permissions = GuildRank::ALL.map(default_rank_permissions);

        let mut guild = Self {
            id: GuildId::UNSAVED,
            name,
            abbreviation,
            leader_serial: founder_serial,
            member_limit,
            members: Vec::new(),
            rank_permissions,
            guildstone: Some(guildstone),
        };
        guild.add_member(founder_serial, GuildRank::Leader)?;

        Ok(guild)
    }

    /// 由持久化資料還原公會（僅供持久化層使用）
    pub(crate) fn restore(
        id: GuildId,
        name: String,
        abbreviation: String,
        leader_serial: u32,
        member_limit: GuildMembershipLimit,
        members: Vec<GuildMember>,
        rank_permissions: [GuildPermissions; GuildRank::COUNT],
        guildstone: Option<Guildstone>,
    ) -> PersistenceResult<Self> {
        let name = validate_name(&name)?;
        let abbreviation = validate_abbreviation(&abbreviation)?;

        if members.len() > member_limit.get() {
            return Err(PersistenceError::validation(
                "公會成員",
                &format!("成員數 {} 超過上限 {}", members.len(), member_limit.get()),
            ));
        }

        for (index, member) in members.iter().enumerate() {
            if members[..index]
                .iter()
                .any(|other| other.player_serial == member.player_serial)
            {
                return Err(PersistenceError::validation(
                    "公會成員",
                    &format!("重複的成員序號: {}", member.player_serial),
                ));
            }
        }

        let leader = members
            .iter()
            .find(|member| member.player_serial == leader_serial)
            .ok_or_else(|| {
                PersistenceError::validation(
                    "公會會長",
                    &format!("會長 {} 不在成員名單中", leader_serial),
                )
            })?;
        if leader.rank != GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會會長",
                &format!("會長 {} 的職位不是 Leader", leader_serial),
            ));
        }

        if members
            .iter()
            .filter(|member| member.rank == GuildRank::Leader)
            .count()
            > 1
        {
            return Err(PersistenceError::validation(
                "公會會長",
                "公會不可同時存在多位 Leader",
            ));
        }

        Ok(Self {
            id,
            name,
            abbreviation,
            leader_serial,
            member_limit,
            members,
            rank_permissions,
            guildstone,
        })
    }

    /// 公會識別碼
    pub const fn id(&self) -> GuildId {
        self.id
    }

    /// 公會名稱
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 公會名稱縮寫
    pub fn abbreviation(&self) -> &str {
        &self.abbreviation
    }

    /// 會長玩家序號
    pub const fn leader_serial(&self) -> u32 {
        self.leader_serial
    }

    /// 成員上限
    pub const fn member_limit(&self) -> GuildMembershipLimit {
        self.member_limit
    }

    /// 成員清單
    pub fn members(&self) -> &[GuildMember] {
        &self.members
    }

    /// 公會石（建立後必有，載入資料允許缺省）
    pub const fn guildstone(&self) -> Option<Guildstone> {
        self.guildstone
    }

    /// 指定職位的權限
    pub const fn rank_permissions(&self, rank: GuildRank) -> GuildPermissions {
        self.rank_permissions[rank.index()]
    }

    /// 所有職位權限（依 `GuildRank::ALL` 索引）
    pub const fn all_rank_permissions(&self) -> &[GuildPermissions; GuildRank::COUNT] {
        &self.rank_permissions
    }

    /// 是否已達成員上限
    pub fn is_full(&self) -> bool {
        self.members.len() >= self.member_limit.get()
    }

    /// 查詢成員
    pub fn member(&self, player_serial: u32) -> Option<GuildMember> {
        self.members
            .iter()
            .copied()
            .find(|member| member.player_serial == player_serial)
    }

    /// 檢查玩家是否具備指定權限
    pub fn has_permission(&self, player_serial: u32, permission: GuildPermissions) -> bool {
        match self.member(player_serial) {
            Some(member) => self.rank_permissions(member.rank).contains(permission),
            None => false,
        }
    }

    /// 調整單一職位權限位元
    pub fn adjust_rank_permission(
        &mut self,
        rank: GuildRank,
        permission: GuildPermissions,
        enabled: bool,
    ) -> PersistenceResult<()> {
        if !permission.is_single_bit() {
            return Err(PersistenceError::validation(
                "公會權限",
                "調整權限時必須指定單一權限位元",
            ));
        }

        let current = self.rank_permissions[rank.index()];
        self.rank_permissions[rank.index()] = if enabled {
            current.union(permission)
        } else {
            current.difference(permission)
        };

        Ok(())
    }

    /// 覆寫指定職位的權限集合
    pub fn set_rank_permissions(
        &mut self,
        rank: GuildRank,
        permissions: GuildPermissions,
    ) -> PersistenceResult<()> {
        GuildPermissions::from_bits(permissions.bits())?;
        self.rank_permissions[rank.index()] = permissions;
        Ok(())
    }

    /// 新增成員（檢查重複、上限與會長唯一性）
    pub fn add_member(&mut self, player_serial: u32, rank: GuildRank) -> PersistenceResult<()> {
        if self.member(player_serial).is_some() {
            return Err(PersistenceError::validation(
                "公會成員",
                &format!("玩家 {} 已在公會中", player_serial),
            ));
        }
        if self.is_full() {
            return Err(PersistenceError::validation(
                "公會成員",
                &format!("公會成員已達上限 {}", self.member_limit.get()),
            ));
        }
        if rank == GuildRank::Leader && player_serial != self.leader_serial {
            return Err(PersistenceError::validation(
                "公會成員",
                "公會僅允許會長擁有 Leader 職位",
            ));
        }

        self.members.push(GuildMember::new(player_serial, rank));
        Ok(())
    }

    /// 設定成員職位（拒絕不存在成員、第二位 Leader 與直接降級現任會長）
    ///
    /// 現任會長的職位只能透過 [`Guild::transfer_leadership`] 變更，確保
    /// `leader_serial` 與 Leader 職位始終一致。
    pub fn set_member_rank(
        &mut self,
        player_serial: u32,
        rank: GuildRank,
    ) -> PersistenceResult<()> {
        if player_serial == self.leader_serial {
            return Err(PersistenceError::validation(
                "公會成員",
                &format!("不可直接變更現任會長 {} 的職位", player_serial),
            ));
        }
        if rank == GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會成員",
                "公會僅允許會長擁有 Leader 職位",
            ));
        }

        let member = self
            .members
            .iter_mut()
            .find(|member| member.player_serial == player_serial)
            .ok_or_else(|| {
                PersistenceError::validation(
                    "公會成員",
                    &format!("玩家 {} 不在公會中", player_serial),
                )
            })?;

        member.rank = rank;
        Ok(())
    }

    /// 移除成員並回傳被移除的紀錄（拒絕不存在成員與現任會長）
    pub fn remove_member(&mut self, player_serial: u32) -> PersistenceResult<GuildMember> {
        if player_serial == self.leader_serial {
            return Err(PersistenceError::validation(
                "公會成員",
                &format!("現任會長 {} 不可被移除", player_serial),
            ));
        }

        let index = self
            .members
            .iter()
            .position(|member| member.player_serial == player_serial)
            .ok_or_else(|| {
                PersistenceError::validation(
                    "公會成員",
                    &format!("玩家 {} 不在公會中", player_serial),
                )
            })?;

        Ok(self.members.remove(index))
    }

    /// 移交會長（先完整驗證，再一次完成降職、升職與 `leader_serial` 更新）
    ///
    /// `former_leader_rank` 由呼叫端決策；預設職位尚待確認規格 `[待確認規格]`。
    pub fn transfer_leadership(
        &mut self,
        new_leader_serial: u32,
        former_leader_rank: GuildRank,
    ) -> PersistenceResult<()> {
        if new_leader_serial == self.leader_serial {
            return Err(PersistenceError::validation(
                "公會會長",
                &format!("玩家 {} 已是現任會長", new_leader_serial),
            ));
        }
        if former_leader_rank == GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會會長",
                "卸任會長的職位不可為 Leader",
            ));
        }

        let new_index = self
            .members
            .iter()
            .position(|member| member.player_serial == new_leader_serial)
            .ok_or_else(|| {
                PersistenceError::validation(
                    "公會會長",
                    &format!("玩家 {} 不在公會中", new_leader_serial),
                )
            })?;
        let former_index = self
            .members
            .iter()
            .position(|member| member.player_serial == self.leader_serial)
            .ok_or_else(|| {
                PersistenceError::validation(
                    "公會會長",
                    &format!("現任會長 {} 不在成員名單中", self.leader_serial),
                )
            })?;

        self.members[former_index].rank = former_leader_rank;
        self.members[new_index].rank = GuildRank::Leader;
        self.leader_serial = new_leader_serial;

        Ok(())
    }

    /// 變更公會名稱
    pub fn set_name(&mut self, name: &str) -> PersistenceResult<()> {
        self.name = validate_name(name)?;
        Ok(())
    }

    /// 變更公會縮寫
    pub fn set_abbreviation(&mut self, abbreviation: &str) -> PersistenceResult<()> {
        self.abbreviation = validate_abbreviation(abbreviation)?;
        Ok(())
    }

    /// 設定公會石
    pub fn set_guildstone(&mut self, guildstone: Option<Guildstone>) {
        self.guildstone = guildstone;
    }

    /// 由持久化層指定資料庫主鍵
    pub(crate) fn assign_id(&mut self, id: GuildId) {
        self.id = id;
    }
}

/// 公會外交關係類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuildDiplomacyKind {
    /// 宣戰（敵對）
    War,
    /// 同盟
    Alliance,
}

impl GuildDiplomacyKind {
    /// 對應的外交操作所需公會權限
    pub const fn required_permission(self) -> GuildPermissions {
        match self {
            Self::War => GuildPermissions::MANAGE_WAR,
            Self::Alliance => GuildPermissions::MANAGE_ALLIANCES,
        }
    }

    /// 穩定的字串表示
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::War => "War",
            Self::Alliance => "Alliance",
        }
    }

    /// 由字串還原
    pub fn from_str(value: &str) -> PersistenceResult<Self> {
        match value {
            "War" => Ok(Self::War),
            "Alliance" => Ok(Self::Alliance),
            other => Err(PersistenceError::validation(
                "公會外交類型",
                &format!("非法的公會外交類型: {}", other),
            )),
        }
    }
}

/// 公會外交關係狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuildDiplomacyStatus {
    /// 待對方確認接受
    Pending,
    /// 生效中
    Active,
}

impl GuildDiplomacyStatus {
    /// 穩定的字串表示
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Active => "Active",
        }
    }

    /// 由字串還原
    pub fn from_str(value: &str) -> PersistenceResult<Self> {
        match value {
            "Pending" => Ok(Self::Pending),
            "Active" => Ok(Self::Active),
            other => Err(PersistenceError::validation(
                "公會外交狀態",
                &format!("非法的公會外交狀態: {}", other),
            )),
        }
    }
}

/// 公會外交狀態變更動作（供審計與歷史紀錄使用）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuildDiplomacyAction {
    /// 發起邀請或宣戰
    Proposed,
    /// 接受邀請或宣戰
    Accepted,
    /// 拒絕邀請或宣戰
    Declined,
    /// 發起方撤回待確認請求
    Cancelled,
    /// 解除同盟或終止戰爭
    Terminated,
    /// 時效到期自動結束
    Expired,
}

impl GuildDiplomacyAction {
    /// 穩定的字串表示
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "Proposed",
            Self::Accepted => "Accepted",
            Self::Declined => "Declined",
            Self::Cancelled => "Cancelled",
            Self::Terminated => "Terminated",
            Self::Expired => "Expired",
        }
    }

    /// 由字串還原
    pub fn from_str(value: &str) -> PersistenceResult<Self> {
        match value {
            "Proposed" => Ok(Self::Proposed),
            "Accepted" => Ok(Self::Accepted),
            "Declined" => Ok(Self::Declined),
            "Cancelled" => Ok(Self::Cancelled),
            "Terminated" => Ok(Self::Terminated),
            "Expired" => Ok(Self::Expired),
            other => Err(PersistenceError::validation(
                "公會外交動作",
                &format!("非法的公會外交動作: {}", other),
            )),
        }
    }
}

/// 公會外交可設定規則參數（皆為 `[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildDiplomacyConfig {
    /// 宣戰是否須經對方確認接受（`[待確認規格]`：預設 `true`，設為 `false` 則單方宣戰即生效）
    pub war_requires_acceptance: bool,
    /// 同盟是否須經對方確認接受（`[待確認規格]`：預設 `true`）
    pub alliance_requires_acceptance: bool,
    /// 待確認請求逾期秒數（`[待確認規格]`：預設 `Some(86_400)` 秒；`None` 表示永不過期）
    pub pending_ttl_secs: Option<u64>,
    /// 宣戰自動持續秒數（`[待確認規格]`：預設 `None` 表示持續至主動終止）
    pub war_duration_secs: Option<u64>,
    /// 拒絕或終止後對同一組公會再次發起外交的冷卻秒數（`[待確認規格]`：預設 `0`）
    pub diplomacy_cooldown_secs: u64,
}

impl Default for GuildDiplomacyConfig {
    fn default() -> Self {
        Self {
            war_requires_acceptance: true,
            alliance_requires_acceptance: true,
            pending_ttl_secs: Some(86_400),
            war_duration_secs: None,
            diplomacy_cooldown_secs: 0,
        }
    }
}

impl GuildDiplomacyConfig {
    /// 檢查該外交類型是否需要對方確認
    pub const fn requires_acceptance(self, kind: GuildDiplomacyKind) -> bool {
        match kind {
            GuildDiplomacyKind::War => self.war_requires_acceptance,
            GuildDiplomacyKind::Alliance => self.alliance_requires_acceptance,
        }
    }
}

/// 正規化的公會外交配對鍵（保證 `guild_a < guild_b` 且皆已持久化）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GuildDiplomacyPair {
    guild_a: GuildId,
    guild_b: GuildId,
}

impl GuildDiplomacyPair {
    /// 建立正規化公會配對；拒絕同公會或未持久化公會
    pub fn new(first: GuildId, second: GuildId) -> PersistenceResult<Self> {
        if first.is_unsaved() || second.is_unsaved() {
            return Err(PersistenceError::validation(
                "公會外交",
                "未持久化的公會不可建立外交關係",
            ));
        }
        if first == second {
            return Err(PersistenceError::validation(
                "公會外交",
                "公會不可與自身建立宣戰或同盟關係",
            ));
        }
        let (guild_a, guild_b) = if first < second {
            (first, second)
        } else {
            (second, first)
        };
        Ok(Self { guild_a, guild_b })
    }

    /// 較小的公會識別碼
    pub const fn guild_a(self) -> GuildId {
        self.guild_a
    }

    /// 較大的公會識別碼
    pub const fn guild_b(self) -> GuildId {
        self.guild_b
    }

    /// 是否包含指定公會
    pub const fn contains(self, guild_id: GuildId) -> bool {
        self.guild_a.value() == guild_id.value() || self.guild_b.value() == guild_id.value()
    }

    /// 取得配對中的另一方公會
    pub const fn other(self, guild_id: GuildId) -> Option<GuildId> {
        if self.guild_a.value() == guild_id.value() {
            Some(self.guild_b)
        } else if self.guild_b.value() == guild_id.value() {
            Some(self.guild_a)
        } else {
            None
        }
    }
}

/// 公會外交關係實體
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildDiplomacyRelation {
    pair: GuildDiplomacyPair,
    kind: GuildDiplomacyKind,
    status: GuildDiplomacyStatus,
    initiator_guild_id: GuildId,
    updated_at_epoch_secs: u64,
    expires_at_epoch_secs: Option<u64>,
}

impl GuildDiplomacyRelation {
    /// 發起外交關係（依設定進入 `Pending` 或直接 `Active`）
    pub fn propose(
        initiator_guild_id: GuildId,
        target_guild_id: GuildId,
        kind: GuildDiplomacyKind,
        now_epoch_secs: u64,
        config: GuildDiplomacyConfig,
    ) -> PersistenceResult<Self> {
        let pair = GuildDiplomacyPair::new(initiator_guild_id, target_guild_id)?;
        let (status, expires_at_epoch_secs) = if config.requires_acceptance(kind) {
            (
                GuildDiplomacyStatus::Pending,
                config
                    .pending_ttl_secs
                    .map(|ttl| now_epoch_secs.saturating_add(ttl)),
            )
        } else {
            let active_ttl = match kind {
                GuildDiplomacyKind::War => config.war_duration_secs,
                GuildDiplomacyKind::Alliance => None,
            };
            (
                GuildDiplomacyStatus::Active,
                active_ttl.map(|ttl| now_epoch_secs.saturating_add(ttl)),
            )
        };

        Ok(Self {
            pair,
            kind,
            status,
            initiator_guild_id,
            updated_at_epoch_secs: now_epoch_secs,
            expires_at_epoch_secs,
        })
    }

    /// 由持久化儲存還原外交關係
    pub fn restore(
        guild_a: GuildId,
        guild_b: GuildId,
        kind: GuildDiplomacyKind,
        status: GuildDiplomacyStatus,
        initiator_guild_id: GuildId,
        updated_at_epoch_secs: u64,
        expires_at_epoch_secs: Option<u64>,
    ) -> PersistenceResult<Self> {
        let pair = GuildDiplomacyPair::new(guild_a, guild_b)?;
        if !pair.contains(initiator_guild_id) {
            return Err(PersistenceError::validation(
                "公會外交",
                "發起公會必須屬於該外交配對",
            ));
        }
        Ok(Self {
            pair,
            kind,
            status,
            initiator_guild_id,
            updated_at_epoch_secs,
            expires_at_epoch_secs,
        })
    }

    /// 接受待確認外交請求（僅目標公會可接受）
    pub fn accept(
        &mut self,
        actor_guild_id: GuildId,
        now_epoch_secs: u64,
        config: GuildDiplomacyConfig,
    ) -> PersistenceResult<()> {
        if !self.pair.contains(actor_guild_id) {
            return Err(PersistenceError::validation(
                "公會外交",
                "公會不屬於此外交關係",
            ));
        }
        if self.status != GuildDiplomacyStatus::Pending {
            return Err(PersistenceError::validation(
                "公會外交",
                "僅待確認狀態的外交請求可以接受",
            ));
        }
        if actor_guild_id == self.initiator_guild_id {
            return Err(PersistenceError::validation(
                "公會外交",
                "發起方不可自行接受自己的外交請求",
            ));
        }
        if self.is_expired(now_epoch_secs) {
            return Err(PersistenceError::validation("公會外交", "外交請求已過期"));
        }

        self.status = GuildDiplomacyStatus::Active;
        self.updated_at_epoch_secs = now_epoch_secs;
        self.expires_at_epoch_secs = match self.kind {
            GuildDiplomacyKind::War => config
                .war_duration_secs
                .map(|ttl| now_epoch_secs.saturating_add(ttl)),
            GuildDiplomacyKind::Alliance => None,
        };
        Ok(())
    }

    /// 驗證是否可由 `actor_guild_id` 拒絕待確認請求
    pub fn validate_decline(
        &self,
        actor_guild_id: GuildId,
        now_epoch_secs: u64,
    ) -> PersistenceResult<()> {
        if !self.pair.contains(actor_guild_id) {
            return Err(PersistenceError::validation(
                "公會外交",
                "公會不屬於此外交關係",
            ));
        }
        if self.status != GuildDiplomacyStatus::Pending {
            return Err(PersistenceError::validation(
                "公會外交",
                "僅待確認狀態的外交請求可以拒絕",
            ));
        }
        if actor_guild_id == self.initiator_guild_id {
            return Err(PersistenceError::validation(
                "公會外交",
                "發起方不可拒絕自己的請求，請改用撤回",
            ));
        }
        if self.is_expired(now_epoch_secs) {
            return Err(PersistenceError::validation("公會外交", "外交請求已過期"));
        }
        Ok(())
    }

    /// 驗證是否可由 `actor_guild_id` 撤回待確認請求
    pub fn validate_cancel(&self, actor_guild_id: GuildId) -> PersistenceResult<()> {
        if !self.pair.contains(actor_guild_id) {
            return Err(PersistenceError::validation(
                "公會外交",
                "公會不屬於此外交關係",
            ));
        }
        if self.status != GuildDiplomacyStatus::Pending {
            return Err(PersistenceError::validation(
                "公會外交",
                "僅待確認狀態的外交請求可以撤回",
            ));
        }
        if actor_guild_id != self.initiator_guild_id {
            return Err(PersistenceError::validation(
                "公會外交",
                "僅發起公會可撤回待確認請求",
            ));
        }
        Ok(())
    }

    /// 驗證是否可由 `actor_guild_id` 解除或終止生效中的關係
    pub fn validate_terminate(&self, actor_guild_id: GuildId) -> PersistenceResult<()> {
        if !self.pair.contains(actor_guild_id) {
            return Err(PersistenceError::validation(
                "公會外交",
                "公會不屬於此外交關係",
            ));
        }
        if self.status != GuildDiplomacyStatus::Active {
            return Err(PersistenceError::validation(
                "公會外交",
                "僅生效中的外交關係可以解除或終止",
            ));
        }
        Ok(())
    }

    /// 是否已超過有效期限
    pub const fn is_expired(&self, now_epoch_secs: u64) -> bool {
        match self.expires_at_epoch_secs {
            Some(deadline) => now_epoch_secs >= deadline,
            None => false,
        }
    }

    /// 正規化配對鍵
    pub const fn pair(&self) -> GuildDiplomacyPair {
        self.pair
    }

    /// 外交類型
    pub const fn kind(&self) -> GuildDiplomacyKind {
        self.kind
    }

    /// 外交狀態
    pub const fn status(&self) -> GuildDiplomacyStatus {
        self.status
    }

    /// 發起公會識別碼
    pub const fn initiator_guild_id(&self) -> GuildId {
        self.initiator_guild_id
    }

    /// 最後更新時間（Unix epoch 秒）
    pub const fn updated_at_epoch_secs(&self) -> u64 {
        self.updated_at_epoch_secs
    }

    /// 到期時間（Unix epoch 秒）
    pub const fn expires_at_epoch_secs(&self) -> Option<u64> {
        self.expires_at_epoch_secs
    }
}

/// 公會外交變更歷史紀錄
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildDiplomacyRecord {
    pub pair: GuildDiplomacyPair,
    pub kind: GuildDiplomacyKind,
    pub action: GuildDiplomacyAction,
    pub actor_guild_id: GuildId,
    pub actor_player_serial: u32,
    pub occurred_at_epoch_secs: u64,
}

fn validate_name(name: &str) -> PersistenceResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(PersistenceError::validation("公會名稱", "名稱不可為空"));
    }
    if trimmed.chars().count() > MAX_GUILD_NAME_LEN {
        return Err(PersistenceError::validation(
            "公會名稱",
            &format!("名稱不可超過 {} 個字元", MAX_GUILD_NAME_LEN),
        ));
    }

    Ok(trimmed.to_string())
}

fn validate_abbreviation(abbreviation: &str) -> PersistenceResult<String> {
    let trimmed = abbreviation.trim();
    if trimmed.is_empty() {
        return Err(PersistenceError::validation("公會縮寫", "縮寫不可為空"));
    }
    if trimmed.chars().count() > MAX_GUILD_ABBREVIATION_LEN {
        return Err(PersistenceError::validation(
            "公會縮寫",
            &format!("縮寫不可超過 {} 個字元", MAX_GUILD_ABBREVIATION_LEN),
        ));
    }

    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(value: usize) -> GuildMembershipLimit {
        GuildMembershipLimit::new(value).expect("建立成員上限失敗")
    }

    fn stone(serial: u32) -> Guildstone {
        Guildstone::new(serial, 0, 100, 200, -5)
    }

    #[test]
    fn default_rank_permissions_match_servuo_matrix() {
        assert_eq!(
            default_rank_permissions(GuildRank::Ronin),
            GuildPermissions::NONE
        );
        assert_eq!(
            default_rank_permissions(GuildRank::Member),
            GuildPermissions::INVITE
                | GuildPermissions::ACCESS_GUILD_ITEMS
                | GuildPermissions::VOTE
        );
        assert_eq!(
            default_rank_permissions(GuildRank::Officer),
            GuildPermissions::REMOVE_LOWEST_RANK
                | GuildPermissions::KICK_MEMBERS
                | GuildPermissions::PROMOTE_DEMOTE
                | GuildPermissions::SET_GUILD_TITLE
                | GuildPermissions::VOTE
        );
        assert_eq!(
            default_rank_permissions(GuildRank::Warlord),
            GuildPermissions::MANAGE_WAR
                | GuildPermissions::MANAGE_ALLIANCES
                | GuildPermissions::ACCESS_GUILD_ITEMS
                | GuildPermissions::VOTE
        );
        assert_eq!(
            default_rank_permissions(GuildRank::Leader),
            GuildPermissions::ALL
        );
    }

    #[test]
    fn create_guild_assigns_founder_as_leader_and_keeps_stone() {
        let guild =
            Guild::create("  Ardor  ", "ARD", 42, limit(5), stone(900)).expect("建立公會失敗");

        assert!(guild.id().is_unsaved());
        assert_eq!(guild.name(), "Ardor");
        assert_eq!(guild.abbreviation(), "ARD");
        assert_eq!(guild.leader_serial(), 42);
        assert_eq!(guild.members().len(), 1);
        assert_eq!(guild.members()[0].rank(), GuildRank::Leader);
        assert_eq!(guild.guildstone(), Some(stone(900)));
        assert!(guild.has_permission(42, GuildPermissions::KICK_MEMBERS));
        assert!(guild.has_permission(42, GuildPermissions::MANAGE_WAR));
        assert!(!guild.has_permission(7, GuildPermissions::INVITE));
    }

    #[test]
    fn create_guild_rejects_invalid_name_and_zero_limit() {
        assert!(GuildMembershipLimit::new(0).is_err());
        assert!(Guild::create("   ", "ARD", 1, limit(5), stone(1)).is_err());
        let too_long = "x".repeat(MAX_GUILD_NAME_LEN + 1);
        assert!(Guild::create(&too_long, "ARD", 1, limit(5), stone(1)).is_err());
        assert!(Guild::create("Ardor", " ", 1, limit(5), stone(1)).is_err());
    }

    #[test]
    fn add_member_enforces_limit_duplicates_and_leader_uniqueness() {
        let mut guild = Guild::create("Ardor", "ARD", 1, limit(2), stone(1)).expect("建立公會失敗");

        guild
            .add_member(2, GuildRank::Member)
            .expect("新增成員失敗");
        assert!(guild.is_full());

        let error = guild
            .add_member(3, GuildRank::Member)
            .expect_err("超過上限應失敗");
        assert!(error.is_validation());
        assert!(guild.add_member(2, GuildRank::Ronin).is_err());
        assert!(guild.add_member(3, GuildRank::Leader).is_err());
    }

    #[test]
    fn rank_permission_adjustment_and_validation() {
        let mut guild = Guild::create("Ardor", "ARD", 1, limit(3), stone(1)).expect("建立公會失敗");

        guild
            .adjust_rank_permission(GuildRank::Member, GuildPermissions::MANAGE_WAR, true)
            .expect("調整權限失敗");
        assert!(
            guild
                .rank_permissions(GuildRank::Member)
                .contains(GuildPermissions::MANAGE_WAR)
        );

        guild
            .adjust_rank_permission(GuildRank::Member, GuildPermissions::INVITE, false)
            .expect("調整權限失敗");
        assert!(
            !guild
                .rank_permissions(GuildRank::Member)
                .contains(GuildPermissions::INVITE)
        );

        assert!(
            guild
                .adjust_rank_permission(
                    GuildRank::Member,
                    GuildPermissions::INVITE | GuildPermissions::VOTE,
                    true
                )
                .is_err()
        );
        assert!(GuildPermissions::from_bits(0xFFFF).is_err());
    }

    fn guild_with_three_members() -> Guild {
        let mut guild =
            Guild::create("Ardor", "ARD", 1, limit(10), stone(1)).expect("建立公會失敗");
        guild
            .add_member(2, GuildRank::Member)
            .expect("新增成員失敗");
        guild
            .add_member(3, GuildRank::Officer)
            .expect("新增成員失敗");
        guild
    }

    #[test]
    fn set_member_rank_updates_member_and_rejects_invalid_targets() {
        let mut guild = guild_with_three_members();

        guild
            .set_member_rank(2, GuildRank::Warlord)
            .expect("設定職位失敗");
        assert_eq!(
            guild.member(2).map(GuildMember::rank),
            Some(GuildRank::Warlord)
        );

        let snapshot = guild.clone();
        assert!(guild.set_member_rank(99, GuildRank::Member).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.set_member_rank(2, GuildRank::Leader).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.set_member_rank(1, GuildRank::Member).is_err());
        assert_eq!(guild, snapshot);
        assert_eq!(guild.leader_serial(), 1);
        assert_eq!(
            guild.member(1).map(GuildMember::rank),
            Some(GuildRank::Leader)
        );
        assert_eq!(guild.members().len(), 3);
    }

    #[test]
    fn remove_member_returns_removed_member_and_rejects_leader() {
        let mut guild = guild_with_three_members();

        let removed = guild.remove_member(2).expect("移除成員失敗");
        assert_eq!(removed, GuildMember::new(2, GuildRank::Member));
        assert!(guild.member(2).is_none());
        assert_eq!(guild.members().len(), 2);

        let snapshot = guild.clone();
        assert!(guild.remove_member(2).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.remove_member(1).is_err());
        assert_eq!(guild, snapshot);
        assert_eq!(guild.leader_serial(), 1);
        assert_eq!(
            guild.member(1).map(GuildMember::rank),
            Some(GuildRank::Leader)
        );
    }

    #[test]
    fn transfer_leadership_swaps_leader_and_demotes_former_leader() {
        let mut guild = guild_with_three_members();

        let snapshot = guild.clone();
        assert!(guild.transfer_leadership(99, GuildRank::Officer).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.transfer_leadership(1, GuildRank::Officer).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.transfer_leadership(2, GuildRank::Leader).is_err());
        assert_eq!(guild, snapshot);

        guild
            .transfer_leadership(2, GuildRank::Officer)
            .expect("移交會長失敗");
        assert_eq!(guild.leader_serial(), 2);
        assert_eq!(
            guild.member(1).map(GuildMember::rank),
            Some(GuildRank::Officer)
        );
        assert_eq!(
            guild.member(2).map(GuildMember::rank),
            Some(GuildRank::Leader)
        );
        assert_eq!(
            guild
                .members()
                .iter()
                .filter(|member| member.rank() == GuildRank::Leader)
                .count(),
            1
        );
        assert_eq!(guild.members().len(), 3);

        let snapshot = guild.clone();
        assert!(guild.transfer_leadership(2, GuildRank::Member).is_err());
        assert_eq!(guild, snapshot);
        assert!(guild.transfer_leadership(99, GuildRank::Member).is_err());
        assert_eq!(guild, snapshot);
    }
}
