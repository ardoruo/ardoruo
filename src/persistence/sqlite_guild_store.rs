//! 公會 SQLite 持久化映射
//!
//! 正規化保存 `guilds`、`guild_members`、`guild_rank_permissions` 與
//! `guildstones`。建立與儲存皆以單一交易完成，避免聚合部分寫入。

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{OptionalExtension, params};
use tracing::info;

use crate::persistence::guild_persistence::{
    Guild, GuildDiplomacyAction, GuildDiplomacyKind, GuildDiplomacyPair, GuildDiplomacyRecord,
    GuildDiplomacyRelation, GuildDiplomacyStatus, GuildId, GuildMember, GuildMembershipLimit,
    GuildPermissions, GuildRank, Guildstone, default_rank_permissions,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS guilds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE
        CHECK (length(trim(name)) BETWEEN 1 AND 40),
    abbreviation TEXT NOT NULL CHECK (length(trim(abbreviation)) >= 1),
    leader_serial INTEGER NOT NULL CHECK (leader_serial >= 0),
    member_limit INTEGER NOT NULL CHECK (member_limit > 0)
);

CREATE TABLE IF NOT EXISTS guild_members (
    guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    player_serial INTEGER NOT NULL CHECK (player_serial >= 0),
    rank INTEGER NOT NULL CHECK (rank BETWEEN 0 AND 4),
    PRIMARY KEY (guild_id, player_serial),
    UNIQUE (player_serial)
);

CREATE TABLE IF NOT EXISTS guild_rank_permissions (
    guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    rank INTEGER NOT NULL CHECK (rank BETWEEN 0 AND 4),
    permissions INTEGER NOT NULL CHECK (permissions BETWEEN 0 AND 511),
    PRIMARY KEY (guild_id, rank)
);

CREATE TABLE IF NOT EXISTS guildstones (
    item_serial INTEGER PRIMARY KEY NOT NULL CHECK (item_serial >= 0),
    guild_id INTEGER NOT NULL UNIQUE REFERENCES guilds(id) ON DELETE CASCADE,
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_guild_members_player_serial
    ON guild_members (player_serial);

CREATE TABLE IF NOT EXISTS guild_diplomacy_relations (
    guild_a INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    guild_b INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('War', 'Alliance')),
    status TEXT NOT NULL CHECK (status IN ('Pending', 'Active')),
    initiator_guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    updated_at INTEGER NOT NULL CHECK (updated_at >= 0),
    expires_at INTEGER CHECK (expires_at IS NULL OR expires_at >= 0),
    PRIMARY KEY (guild_a, guild_b),
    CHECK (guild_a < guild_b)
);

CREATE TABLE IF NOT EXISTS guild_diplomacy_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_a INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    guild_b INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('War', 'Alliance')),
    action TEXT NOT NULL CHECK (action IN ('Proposed', 'Accepted', 'Declined', 'Cancelled', 'Terminated', 'Expired')),
    actor_guild_id INTEGER NOT NULL,
    actor_player_serial INTEGER NOT NULL CHECK (actor_player_serial >= 0),
    occurred_at INTEGER NOT NULL CHECK (occurred_at >= 0),
    CHECK (guild_a < guild_b)
);

CREATE INDEX IF NOT EXISTS idx_guild_diplomacy_history_guilds
    ON guild_diplomacy_history (guild_a, guild_b, id DESC);
"#;

/// SQLite 公會聚合儲存
#[derive(Debug, Clone)]
pub struct SqliteGuildStore {
    db: SqliteDb,
}

impl SqliteGuildStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化公會資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立公會儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 初始化公會相關資料表與索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化公會資料表 Schema", e))
        })
    }

    /// 建立公會與公會石（單一交易，創辦人自動成為 Leader）
    pub fn create_guild(
        &self,
        name: &str,
        abbreviation: &str,
        founder_serial: u32,
        member_limit: GuildMembershipLimit,
        guildstone: Guildstone,
    ) -> PersistenceResult<Guild> {
        let guild = Guild::create(name, abbreviation, founder_serial, member_limit, guildstone)?;

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction()
                .map_err(|e| PersistenceError::database("開啟建立公會交易", e))?;

            let duplicate_name: Option<i64> = tx
                .query_row(
                    "SELECT id FROM guilds WHERE name = ?1 COLLATE NOCASE",
                    params![guild.name()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢公會名稱重複", e))?;
            if duplicate_name.is_some() {
                return Err(PersistenceError::validation(
                    "公會名稱",
                    &format!("公會名稱已存在: {}", guild.name()),
                ));
            }

            let founder_guild: Option<i64> = tx
                .query_row(
                    "SELECT guild_id FROM guild_members WHERE player_serial = ?1",
                    params![i64::from(founder_serial)],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢創辦人既有公會", e))?;
            if founder_guild.is_some() {
                return Err(PersistenceError::validation(
                    "公會創辦人",
                    &format!("創辦人 {} 已加入其他公會", founder_serial),
                ));
            }

            let duplicate_stone: Option<i64> = tx
                .query_row(
                    "SELECT item_serial FROM guildstones WHERE item_serial = ?1",
                    params![i64::from(guildstone.item_serial())],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢公會石重複", e))?;
            if duplicate_stone.is_some() {
                return Err(PersistenceError::validation(
                    "公會石",
                    &format!("公會石序號已存在: {}", guildstone.item_serial()),
                ));
            }

            tx.execute(
                "INSERT INTO guilds (name, abbreviation, leader_serial, member_limit)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    guild.name(),
                    guild.abbreviation(),
                    i64::from(guild.leader_serial()),
                    usize_to_i64(guild.member_limit().get(), "公會成員上限")?,
                ],
            )
            .map_err(|e| PersistenceError::database("新增公會", e))?;

            let id = GuildId::new(tx.last_insert_rowid())?;
            let mut guild = guild;
            guild.assign_id(id);

            insert_children(&tx, &guild)?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交建立公會交易", e))?;

            Ok(guild)
        })
    }

    /// 儲存整個公會聚合（單一交易覆寫成員、職位權限與公會石）
    pub fn save_guild(&self, guild: &Guild) -> PersistenceResult<()> {
        if guild.id().is_unsaved() {
            return Err(PersistenceError::validation(
                "公會識別碼",
                "未持久化的公會不可直接儲存",
            ));
        }
        let guild = guild.clone();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction()
                .map_err(|e| PersistenceError::database("開啟儲存公會交易", e))?;

            let updated = tx
                .execute(
                    "UPDATE guilds
                     SET name = ?1, abbreviation = ?2, leader_serial = ?3, member_limit = ?4
                     WHERE id = ?5",
                    params![
                        guild.name(),
                        guild.abbreviation(),
                        i64::from(guild.leader_serial()),
                        usize_to_i64(guild.member_limit().get(), "公會成員上限")?,
                        guild.id().value(),
                    ],
                )
                .map_err(|e| PersistenceError::database("更新公會", e))?;
            if updated == 0 {
                return Err(PersistenceError::not_found(
                    "公會",
                    &guild.id().value().to_string(),
                ));
            }

            tx.execute(
                "DELETE FROM guild_members WHERE guild_id = ?1",
                params![guild.id().value()],
            )
            .map_err(|e| PersistenceError::database("清除公會成員", e))?;
            tx.execute(
                "DELETE FROM guild_rank_permissions WHERE guild_id = ?1",
                params![guild.id().value()],
            )
            .map_err(|e| PersistenceError::database("清除公會職位權限", e))?;
            tx.execute(
                "DELETE FROM guildstones WHERE guild_id = ?1",
                params![guild.id().value()],
            )
            .map_err(|e| PersistenceError::database("清除公會石", e))?;

            insert_children(&tx, &guild)?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交儲存公會交易", e))
        })
    }

    /// 載入所有公會聚合（含職位權限與公會石座標）
    pub fn load_guilds(&self) -> PersistenceResult<Vec<Guild>> {
        self.db.execute_read(|conn| {
            let guild_rows = conn
                .prepare(
                    "SELECT id, name, abbreviation, leader_serial, member_limit
                     FROM guilds ORDER BY id",
                )
                .map_err(|e| PersistenceError::database("準備查詢公會", e))?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("查詢公會", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| PersistenceError::database("收集公會資料", e))?;

            let member_rows = conn
                .prepare(
                    "SELECT guild_id, player_serial, rank
                     FROM guild_members ORDER BY guild_id, rank, player_serial",
                )
                .map_err(|e| PersistenceError::database("準備查詢公會成員", e))?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("查詢公會成員", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| PersistenceError::database("收集公會成員", e))?;

            let permission_rows = conn
                .prepare(
                    "SELECT guild_id, rank, permissions
                     FROM guild_rank_permissions ORDER BY guild_id, rank",
                )
                .map_err(|e| PersistenceError::database("準備查詢公會職位權限", e))?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("查詢公會職位權限", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| PersistenceError::database("收集公會職位權限", e))?;

            let stone_rows = conn
                .prepare(
                    "SELECT guild_id, item_serial, map_id, x, y, z
                     FROM guildstones ORDER BY guild_id",
                )
                .map_err(|e| PersistenceError::database("準備查詢公會石", e))?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("查詢公會石", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| PersistenceError::database("收集公會石", e))?;

            let mut members: HashMap<i64, Vec<GuildMember>> = HashMap::new();
            for (guild_id, player_serial, rank) in member_rows {
                members.entry(guild_id).or_default().push(GuildMember::new(
                    i64_to_u32(player_serial, "公會成員序號")?,
                    GuildRank::from_i64(rank)?,
                ));
            }

            let mut permissions: HashMap<i64, [GuildPermissions; GuildRank::COUNT]> =
                HashMap::new();
            for (guild_id, rank, bits) in permission_rows {
                let rank = GuildRank::from_i64(rank)?;
                let bits = u16::try_from(bits).map_err(|_| {
                    PersistenceError::validation("公會權限", &format!("權限位元溢位: {}", bits))
                })?;
                let entry = permissions
                    .entry(guild_id)
                    .or_insert_with(|| GuildRank::ALL.map(default_rank_permissions));
                entry[rank.index()] = GuildPermissions::from_bits(bits)?;
            }

            let mut stones: HashMap<i64, Guildstone> = HashMap::new();
            for (guild_id, item_serial, map_id, x, y, z) in stone_rows {
                stones.insert(
                    guild_id,
                    Guildstone::new(
                        i64_to_u32(item_serial, "公會石序號")?,
                        i64_to_u32(map_id, "公會石地圖")?,
                        i64_to_u16(x, "公會石 X 座標")?,
                        i64_to_u16(y, "公會石 Y 座標")?,
                        i64_to_i8(z, "公會石 Z 座標")?,
                    ),
                );
            }

            let mut guilds = Vec::with_capacity(guild_rows.len());
            for (id, name, abbreviation, leader_serial, member_limit) in guild_rows {
                let member_limit = usize::try_from(member_limit).map_err(|_| {
                    PersistenceError::validation(
                        "公會成員上限",
                        &format!("非法的成員上限: {}", member_limit),
                    )
                })?;
                let rank_permissions = permissions
                    .remove(&id)
                    .unwrap_or_else(|| GuildRank::ALL.map(default_rank_permissions));

                guilds.push(Guild::restore(
                    GuildId::new(id)?,
                    name,
                    abbreviation,
                    i64_to_u32(leader_serial, "公會會長序號")?,
                    GuildMembershipLimit::new(member_limit)?,
                    members.remove(&id).unwrap_or_default(),
                    rank_permissions,
                    stones.remove(&id),
                )?);
            }

            info!("載入 {} 個公會", guilds.len());
            Ok(guilds)
        })
    }

    /// 儲存或更新公會外交關係（單一交易）
    pub fn save_diplomacy_relation(
        &self,
        relation: &GuildDiplomacyRelation,
    ) -> PersistenceResult<()> {
        let pair = relation.pair();
        let kind = relation.kind().as_str().to_string();
        let status = relation.status().as_str().to_string();
        let initiator = relation.initiator_guild_id().value();
        let updated_at = u64_to_i64(relation.updated_at_epoch_secs(), "外交更新時間")?;
        let expires_at = relation
            .expires_at_epoch_secs()
            .map(|v| u64_to_i64(v, "外交到期時間"))
            .transpose()?;

        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO guild_diplomacy_relations
                 (guild_a, guild_b, kind, status, initiator_guild_id, updated_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(guild_a, guild_b) DO UPDATE SET
                     kind = excluded.kind,
                     status = excluded.status,
                     initiator_guild_id = excluded.initiator_guild_id,
                     updated_at = excluded.updated_at,
                     expires_at = excluded.expires_at",
                params![
                    pair.guild_a().value(),
                    pair.guild_b().value(),
                    kind,
                    status,
                    initiator,
                    updated_at,
                    expires_at,
                ],
            )
            .map_err(|e| PersistenceError::database("儲存公會外交關係", e))?;
            Ok(())
        })
    }

    /// 刪除公會外交關係（例如拒絕、撤回、解除或過期）
    pub fn delete_diplomacy_relation(&self, pair: GuildDiplomacyPair) -> PersistenceResult<()> {
        self.db.execute_write(move |conn| {
            conn.execute(
                "DELETE FROM guild_diplomacy_relations WHERE guild_a = ?1 AND guild_b = ?2",
                params![pair.guild_a().value(), pair.guild_b().value()],
            )
            .map_err(|e| PersistenceError::database("刪除公會外交關係", e))?;
            Ok(())
        })
    }

    /// 寫入一筆公會外交變更紀錄
    pub fn append_diplomacy_record(&self, record: &GuildDiplomacyRecord) -> PersistenceResult<()> {
        let pair = record.pair;
        let kind = record.kind.as_str().to_string();
        let action = record.action.as_str().to_string();
        let actor_guild_id = record.actor_guild_id.value();
        let actor_player_serial = i64::from(record.actor_player_serial);
        let occurred_at = u64_to_i64(record.occurred_at_epoch_secs, "外交紀錄時間")?;

        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO guild_diplomacy_history
                 (guild_a, guild_b, kind, action, actor_guild_id, actor_player_serial, occurred_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    pair.guild_a().value(),
                    pair.guild_b().value(),
                    kind,
                    action,
                    actor_guild_id,
                    actor_player_serial,
                    occurred_at,
                ],
            )
            .map_err(|e| PersistenceError::database("寫入公會外交變更紀錄", e))?;
            Ok(())
        })
    }

    /// 載入所有未結束的公會外交關係
    pub fn load_diplomacy_relations(&self) -> PersistenceResult<Vec<GuildDiplomacyRelation>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT guild_a, guild_b, kind, status, initiator_guild_id, updated_at, expires_at
                     FROM guild_diplomacy_relations
                     ORDER BY guild_a ASC, guild_b ASC",
                )
                .map_err(|e| PersistenceError::database("查詢公會外交關係", e))?;

            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("讀取公會外交關係", e))?;

            let mut out = Vec::new();
            for row in rows {
                let (a, b, kind_str, status_str, initiator, updated_at, expires_at) =
                    row.map_err(|e| PersistenceError::database("解析公會外交關係", e))?;
                out.push(GuildDiplomacyRelation::restore(
                    GuildId::new(a)?,
                    GuildId::new(b)?,
                    GuildDiplomacyKind::from_str(&kind_str)?,
                    GuildDiplomacyStatus::from_str(&status_str)?,
                    GuildId::new(initiator)?,
                    i64_to_u64(updated_at, "外交更新時間")?,
                    expires_at
                        .map(|v| i64_to_u64(v, "外交到期時間"))
                        .transpose()?,
                )?);
            }
            Ok(out)
        })
    }

    /// 載入公會外交變更紀錄（可選依公會篩選）
    pub fn load_diplomacy_history(
        &self,
        guild_id: Option<GuildId>,
    ) -> PersistenceResult<Vec<GuildDiplomacyRecord>> {
        self.db.execute_read(|conn| {
            let sql = if guild_id.is_some() {
                "SELECT guild_a, guild_b, kind, action, actor_guild_id, actor_player_serial, occurred_at
                 FROM guild_diplomacy_history
                 WHERE guild_a = ?1 OR guild_b = ?1
                 ORDER BY id ASC"
            } else {
                "SELECT guild_a, guild_b, kind, action, actor_guild_id, actor_player_serial, occurred_at
                 FROM guild_diplomacy_history
                 ORDER BY id ASC"
            };
            let mut stmt = conn
                .prepare(sql)
                .map_err(|e| PersistenceError::database("查詢公會外交歷史", e))?;

            let parse_row = |row: &rusqlite::Row<'_>| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            };

            let rows = match guild_id {
                Some(id) => stmt
                    .query_map(params![id.value()], parse_row)
                    .map_err(|e| PersistenceError::database("讀取公會外交歷史", e))?
                    .collect::<Result<Vec<_>, _>>(),
                None => stmt
                    .query_map([], parse_row)
                    .map_err(|e| PersistenceError::database("讀取公會外交歷史", e))?
                    .collect::<Result<Vec<_>, _>>(),
            }
            .map_err(|e| PersistenceError::database("解析公會外交歷史", e))?;

            let mut out = Vec::with_capacity(rows.len());
            for (a, b, kind_str, action_str, actor_guild, actor_player, occurred_at) in rows {
                out.push(GuildDiplomacyRecord {
                    pair: GuildDiplomacyPair::new(GuildId::new(a)?, GuildId::new(b)?)?,
                    kind: GuildDiplomacyKind::from_str(&kind_str)?,
                    action: GuildDiplomacyAction::from_str(&action_str)?,
                    actor_guild_id: GuildId::new(actor_guild)?,
                    actor_player_serial: i64_to_u32(actor_player, "操作者玩家序號")?,
                    occurred_at_epoch_secs: i64_to_u64(occurred_at, "外交紀錄時間")?,
                });
            }
            Ok(out)
        })
    }
}

/// 寫入公會子資料表（成員、職位權限、公會石）
fn insert_children(conn: &rusqlite::Connection, guild: &Guild) -> PersistenceResult<()> {
    for member in guild.members() {
        conn.execute(
            "INSERT INTO guild_members (guild_id, player_serial, rank)
             VALUES (?1, ?2, ?3)",
            params![
                guild.id().value(),
                i64::from(member.player_serial()),
                member.rank().as_i64(),
            ],
        )
        .map_err(|e| PersistenceError::database("寫入公會成員", e))?;
    }

    for rank in GuildRank::ALL {
        conn.execute(
            "INSERT INTO guild_rank_permissions (guild_id, rank, permissions)
             VALUES (?1, ?2, ?3)",
            params![
                guild.id().value(),
                rank.as_i64(),
                i64::from(guild.rank_permissions(rank).bits()),
            ],
        )
        .map_err(|e| PersistenceError::database("寫入公會職位權限", e))?;
    }

    if let Some(stone) = guild.guildstone() {
        conn.execute(
            "INSERT INTO guildstones (item_serial, guild_id, map_id, x, y, z)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                i64::from(stone.item_serial()),
                guild.id().value(),
                i64::from(stone.map_id()),
                i64::from(stone.x()),
                i64::from(stone.y()),
                i64::from(stone.z()),
            ],
        )
        .map_err(|e| PersistenceError::database("寫入公會石", e))?;
    }

    Ok(())
}

fn usize_to_i64(value: usize, field: &str) -> PersistenceResult<i64> {
    i64::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("數值溢位: {}", value)))
}

fn u64_to_i64(value: u64, field: &str) -> PersistenceResult<i64> {
    i64::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("數值溢位: {}", value)))
}

fn i64_to_u64(value: i64, field: &str) -> PersistenceResult<u64> {
    u64::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("無效的整數值: {}", value)))
}

fn i64_to_u32(value: i64, field: &str) -> PersistenceResult<u32> {
    u32::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("無效的整數值: {}", value)))
}

fn i64_to_u16(value: i64, field: &str) -> PersistenceResult<u16> {
    u16::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("無效的整數值: {}", value)))
}

fn i64_to_i8(value: i64, field: &str) -> PersistenceResult<i8> {
    i8::try_from(value)
        .map_err(|_| PersistenceError::validation(field, &format!("無效的整數值: {}", value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn limit(value: usize) -> GuildMembershipLimit {
        GuildMembershipLimit::new(value).expect("建立成員上限失敗")
    }

    fn stone(serial: u32, x: u16, y: u16, z: i8) -> Guildstone {
        Guildstone::new(serial, 0, x, y, z)
    }

    #[test]
    fn create_and_reload_restores_full_aggregate() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("guild.sqlite");

        let guild_id = {
            let store = SqliteGuildStore::open(&db_path).expect("開啟公會儲存失敗");
            let mut guild = store
                .create_guild("Ardor", "ARD", 100, limit(2), stone(900, 1234, 567, -3))
                .expect("建立公會失敗");

            guild
                .add_member(101, GuildRank::Officer)
                .expect("新增成員失敗");
            guild
                .set_rank_permissions(
                    GuildRank::Officer,
                    GuildPermissions::INVITE | GuildPermissions::MANAGE_WAR,
                )
                .expect("設定權限失敗");
            store.save_guild(&guild).expect("儲存公會失敗");

            assert!(!guild.id().is_unsaved());
            guild.id()
        };

        let store = SqliteGuildStore::open(&db_path).expect("重開公會儲存失敗");
        let guilds = store.load_guilds().expect("載入公會失敗");
        assert_eq!(guilds.len(), 1);

        let guild = &guilds[0];
        assert_eq!(guild.id(), guild_id);
        assert_eq!(guild.name(), "Ardor");
        assert_eq!(guild.abbreviation(), "ARD");
        assert_eq!(guild.leader_serial(), 100);
        assert_eq!(guild.member_limit(), limit(2));
        assert_eq!(guild.members().len(), 2);
        assert_eq!(guild.member(100).map(|m| m.rank()), Some(GuildRank::Leader));
        assert_eq!(
            guild.member(101).map(|m| m.rank()),
            Some(GuildRank::Officer)
        );
        assert_eq!(
            guild.rank_permissions(GuildRank::Officer),
            GuildPermissions::INVITE | GuildPermissions::MANAGE_WAR
        );
        assert_eq!(
            guild.rank_permissions(GuildRank::Member),
            default_rank_permissions(GuildRank::Member)
        );
        assert_eq!(guild.guildstone(), Some(stone(900, 1234, 567, -3)));
    }

    #[test]
    fn create_guild_rejects_duplicate_name_founder_and_stone() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("guild_conflict.sqlite");
        let store = SqliteGuildStore::open(&db_path).expect("開啟公會儲存失敗");

        store
            .create_guild("Ardor", "ARD", 1, limit(2), stone(900, 1, 2, 0))
            .expect("建立第一個公會失敗");

        assert!(
            store
                .create_guild("ardor", "ARD", 2, limit(2), stone(901, 1, 2, 0))
                .is_err()
        );
        assert!(
            store
                .create_guild("Other", "OTH", 1, limit(2), stone(902, 1, 2, 0))
                .is_err()
        );
        assert!(
            store
                .create_guild("Other", "OTH", 2, limit(2), stone(900, 1, 2, 0))
                .is_err()
        );
    }

    #[test]
    fn membership_limit_is_injected_and_enforced() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("guild_limit.sqlite");
        let store = SqliteGuildStore::open(&db_path).expect("開啟公會儲存失敗");

        let mut guild = store
            .create_guild("Ardor", "ARD", 1, limit(2), stone(900, 1, 2, 0))
            .expect("建立公會失敗");

        guild
            .add_member(2, GuildRank::Member)
            .expect("新增成員失敗");
        assert!(guild.add_member(3, GuildRank::Member).is_err());
        assert!(guild.is_full());
    }

    #[test]
    fn diplomacy_relation_and_history_round_trip() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("guild_diplomacy.sqlite");
        let store = SqliteGuildStore::open(&db_path).expect("開啟公會儲存失敗");

        let alpha = store
            .create_guild("Alpha", "ALP", 1, limit(10), stone(901, 1, 1, 0))
            .expect("建立 Alpha 失敗");
        let beta = store
            .create_guild("Beta", "BET", 2, limit(10), stone(902, 2, 2, 0))
            .expect("建立 Beta 失敗");

        let cfg = crate::persistence::GuildDiplomacyConfig::default();
        let mut rel = GuildDiplomacyRelation::propose(
            alpha.id(),
            beta.id(),
            GuildDiplomacyKind::War,
            1_000,
            cfg,
        )
        .expect("建立宣戰請求失敗");
        store
            .save_diplomacy_relation(&rel)
            .expect("儲存 Pending 外交失敗");

        rel.accept(beta.id(), 1_050, cfg).expect("接受宣戰失敗");
        store
            .save_diplomacy_relation(&rel)
            .expect("更新 Active 外交失敗");

        let record = GuildDiplomacyRecord {
            pair: rel.pair(),
            kind: GuildDiplomacyKind::War,
            action: GuildDiplomacyAction::Accepted,
            actor_guild_id: beta.id(),
            actor_player_serial: 2,
            occurred_at_epoch_secs: 1_050,
        };
        store
            .append_diplomacy_record(&record)
            .expect("寫入外交歷史失敗");

        drop(store);
        let reopened = SqliteGuildStore::open(&db_path).expect("重開公會儲存失敗");
        let loaded_relations = reopened
            .load_diplomacy_relations()
            .expect("載入外交關係失敗");
        assert_eq!(loaded_relations, vec![rel.clone()]);

        let loaded_history = reopened
            .load_diplomacy_history(Some(alpha.id()))
            .expect("載入外交歷史失敗");
        assert_eq!(loaded_history, vec![record]);

        reopened
            .delete_diplomacy_relation(rel.pair())
            .expect("刪除外交關係失敗");
        assert!(
            reopened
                .load_diplomacy_relations()
                .expect("載入外交關係失敗")
                .is_empty()
        );
    }
}
