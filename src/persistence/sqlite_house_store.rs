//! 房屋 SQLite 持久化映射（`T-04-02`）
//!
//! 正規化保存 `houses` 與 `house_components`，寫入與刪除皆以單一交易完成，
//! 確保房屋 Multi 主體、牆體、地板、門扇與門牌在伺服器重啟後可完整重建。

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{OptionalExtension, params};

use crate::persistence::house_persistence::{
    HouseAccessEntryRecord, HouseAccessRole, HouseComponentKind, HouseComponentRecord,
    HouseLockdownRecord, HouseRecord, HouseSecureRecord,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS houses (
    house_id INTEGER PRIMARY KEY NOT NULL CHECK (house_id > 0),
    house_serial INTEGER NOT NULL UNIQUE CHECK (house_serial >= 0),
    multi_id INTEGER NOT NULL CHECK (multi_id >= 0),
    half_width INTEGER NOT NULL CHECK (half_width >= 0),
    half_length INTEGER NOT NULL CHECK (half_length >= 0),
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL,
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    owner_account_id TEXT,
    name TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS house_components (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL UNIQUE CHECK (serial >= 0),
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 4),
    item_id INTEGER NOT NULL CHECK (item_id >= 0),
    offset_x INTEGER NOT NULL,
    offset_y INTEGER NOT NULL,
    offset_z INTEGER NOT NULL,
    blocks_movement INTEGER NOT NULL CHECK (blocks_movement IN (0, 1)),
    closed_item_id INTEGER NOT NULL CHECK (closed_item_id >= 0),
    open_item_id INTEGER NOT NULL CHECK (open_item_id >= 0),
    open_offset_dx INTEGER NOT NULL,
    open_offset_dy INTEGER NOT NULL,
    is_open INTEGER NOT NULL CHECK (is_open IN (0, 1)),
    locked INTEGER NOT NULL CHECK (locked IN (0, 1)),
    lock_id INTEGER NOT NULL CHECK (lock_id >= 0),
    key_id INTEGER NOT NULL CHECK (key_id >= 0),
    name TEXT NOT NULL,
    PRIMARY KEY (house_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_houses_owner_serial
    ON houses (owner_serial);
CREATE INDEX IF NOT EXISTS idx_house_components_house_id
    ON house_components (house_id);

CREATE TABLE IF NOT EXISTS house_access_list (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    role INTEGER NOT NULL CHECK (role BETWEEN 0 AND 2),
    PRIMARY KEY (house_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_house_access_list_house_id
    ON house_access_list (house_id);

CREATE TABLE IF NOT EXISTS house_lockdowns (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    locked_by INTEGER NOT NULL CHECK (locked_by >= 0),
    PRIMARY KEY (house_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_house_lockdowns_house_id
    ON house_lockdowns (house_id);

CREATE TABLE IF NOT EXISTS house_secures (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    PRIMARY KEY (house_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_house_secures_house_id
    ON house_secures (house_id);
"#;

/// SQLite 房屋聚合儲存
#[derive(Debug, Clone)]
pub struct SqliteHouseStore {
    db: SqliteDb,
}

impl SqliteHouseStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化房屋資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立房屋儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 初始化房屋相關資料表與索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化房屋資料表 Schema", e))
        })
    }

    /// 單一交易儲存或更新房屋與其所有附屬組件
    pub fn save_house(&self, house: &HouseRecord) -> PersistenceResult<()> {
        if house.house_id == 0 {
            return Err(PersistenceError::validation(
                "house_id",
                "house_id 不可為 0",
            ));
        }

        let house = house.clone();
        self.db.execute_write(move |conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| PersistenceError::database("開啟儲存房屋交易", e))?;

            tx.execute(
                r#"
                INSERT INTO houses (
                    house_id, house_serial, multi_id, half_width, half_length,
                    map_id, x, y, z, owner_serial, owner_account_id, name
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                ON CONFLICT(house_id) DO UPDATE SET
                    house_serial = excluded.house_serial,
                    multi_id = excluded.multi_id,
                    half_width = excluded.half_width,
                    half_length = excluded.half_length,
                    map_id = excluded.map_id,
                    x = excluded.x,
                    y = excluded.y,
                    z = excluded.z,
                    owner_serial = excluded.owner_serial,
                    owner_account_id = excluded.owner_account_id,
                    name = excluded.name
                "#,
                params![
                    house.house_id as i64,
                    i64::from(house.house_serial),
                    i64::from(house.multi_id),
                    house.half_width,
                    house.half_length,
                    i64::from(house.map_id),
                    house.x,
                    house.y,
                    i32::from(house.z),
                    i64::from(house.owner_serial),
                    house.owner_account_id.as_deref(),
                    house.name,
                ],
            )
            .map_err(|e| PersistenceError::database("寫入 houses 資料列", e))?;

            tx.execute(
                "DELETE FROM house_components WHERE house_id = ?1",
                params![house.house_id as i64],
            )
            .map_err(|e| PersistenceError::database("清除舊房屋組件", e))?;

            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO house_components (
                            house_id, serial, kind, item_id,
                            offset_x, offset_y, offset_z, blocks_movement,
                            closed_item_id, open_item_id, open_offset_dx, open_offset_dy,
                            is_open, locked, lock_id, key_id, name
                        )
                        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備寫入 house_components", e))?;

                for comp in &house.components {
                    stmt.execute(params![
                        house.house_id as i64,
                        i64::from(comp.serial),
                        i64::from(comp.kind.as_code()),
                        i64::from(comp.item_id),
                        comp.offset_x,
                        comp.offset_y,
                        i32::from(comp.offset_z),
                        i32::from(comp.blocks_movement),
                        i64::from(comp.closed_item_id),
                        i64::from(comp.open_item_id),
                        comp.open_offset_dx,
                        comp.open_offset_dy,
                        i32::from(comp.is_open),
                        i32::from(comp.locked),
                        i64::from(comp.lock_id),
                        i64::from(comp.key_id),
                        comp.name,
                    ])
                    .map_err(|e| PersistenceError::database("寫入房屋附屬組件", e))?;
                }
            }

            tx.execute(
                "DELETE FROM house_access_list WHERE house_id = ?1",
                params![house.house_id as i64],
            )
            .map_err(|e| PersistenceError::database("清除舊房屋授權名單", e))?;

            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO house_access_list (house_id, serial, role)
                        VALUES (?1, ?2, ?3)
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備寫入 house_access_list", e))?;

                for entry in &house.access_list {
                    stmt.execute(params![
                        house.house_id as i64,
                        i64::from(entry.serial),
                        i64::from(entry.role.as_code()),
                    ])
                    .map_err(|e| PersistenceError::database("寫入房屋授權名單", e))?;
                }
            }

            tx.execute(
                "DELETE FROM house_lockdowns WHERE house_id = ?1",
                params![house.house_id as i64],
            )
            .map_err(|e| PersistenceError::database("清除舊房屋 Lockdown 清單", e))?;

            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO house_lockdowns (house_id, serial, locked_by)
                        VALUES (?1, ?2, ?3)
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備寫入 house_lockdowns", e))?;

                for entry in &house.lockdowns {
                    stmt.execute(params![
                        house.house_id as i64,
                        i64::from(entry.serial),
                        i64::from(entry.locked_by),
                    ])
                    .map_err(|e| PersistenceError::database("寫入房屋 Lockdown 清單", e))?;
                }
            }

            tx.execute(
                "DELETE FROM house_secures WHERE house_id = ?1",
                params![house.house_id as i64],
            )
            .map_err(|e| PersistenceError::database("清除舊房屋 Secure 清單", e))?;

            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO house_secures (house_id, serial, owner_serial)
                        VALUES (?1, ?2, ?3)
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備寫入 house_secures", e))?;

                for entry in &house.secures {
                    stmt.execute(params![
                        house.house_id as i64,
                        i64::from(entry.serial),
                        i64::from(entry.owner_serial),
                    ])
                    .map_err(|e| PersistenceError::database("寫入房屋 Secure 清單", e))?;
                }
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交房屋寫入交易", e))?;
            Ok(())
        })
    }

    /// 刪除指定房屋（`ON DELETE CASCADE` 一併刪除附屬組件）
    pub fn delete_house(&self, house_id: u64) -> PersistenceResult<bool> {
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM houses WHERE house_id = ?1",
                    params![house_id as i64],
                )
                .map_err(|e| PersistenceError::database("刪除房屋紀錄", e))?;
            Ok(affected > 0)
        })
    }

    /// 載入所有已儲存之房屋與附屬組件
    pub fn load_houses(&self) -> PersistenceResult<Vec<HouseRecord>> {
        self.db.execute_read(|conn| {
            let mut house_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, house_serial, multi_id, half_width, half_length,
                           map_id, x, y, z, owner_serial, owner_account_id, name
                    FROM houses
                    ORDER BY house_id ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢所有房屋", e))?;

            let mut rows = house_stmt
                .query([])
                .map_err(|e| PersistenceError::database("執行房屋查詢", e))?;

            let mut houses = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取房屋資料列", e))?
            {
                houses.push(parse_house_row(row)?);
            }

            if houses.is_empty() {
                return Ok(houses);
            }

            let mut comp_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, serial, kind, item_id,
                           offset_x, offset_y, offset_z, blocks_movement,
                           closed_item_id, open_item_id, open_offset_dx, open_offset_dy,
                           is_open, locked, lock_id, key_id, name
                    FROM house_components
                    ORDER BY house_id ASC, kind ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢房屋附屬組件", e))?;

            let mut comp_rows = comp_stmt
                .query([])
                .map_err(|e| PersistenceError::database("執行房屋組件查詢", e))?;

            let mut comp_map: HashMap<u64, Vec<HouseComponentRecord>> = HashMap::new();
            while let Some(row) = comp_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取房屋組件資料列", e))?
            {
                let house_id = u64::try_from(row.get::<_, i64>(0).map_err(|e| {
                    PersistenceError::database("讀取 house_components.house_id", e)
                })?)
                .map_err(|e| {
                    PersistenceError::validation("house_id", &format!("無效 house_id: {}", e))
                })?;
                let comp = parse_component_row(row)?;
                comp_map.entry(house_id).or_default().push(comp);
            }

            for house in &mut houses {
                if let Some(comps) = comp_map.remove(&house.house_id) {
                    house.components = comps;
                }
            }

            let mut access_map = load_access_map(conn)?;
            for house in &mut houses {
                if let Some(entries) = access_map.remove(&house.house_id) {
                    house.access_list = entries;
                }
            }

            let mut lockdown_map = load_lockdown_map(conn)?;
            for house in &mut houses {
                if let Some(entries) = lockdown_map.remove(&house.house_id) {
                    house.lockdowns = entries;
                }
            }

            let mut secure_map = load_secure_map(conn)?;
            for house in &mut houses {
                if let Some(entries) = secure_map.remove(&house.house_id) {
                    house.secures = entries;
                }
            }

            Ok(houses)
        })
    }

    /// 依擁有者序列號載入名下所有房屋與附屬組件（參數化查詢）
    ///
    /// 供 Web 管理後台角色財產聚合查詢使用；主查詢以 `owner_serial = ?1`
    /// 參數化過濾，附屬資料表再以 `house_id = ?1` 參數化逐棟載入，
    /// 避免以字串拼接 SQL 造成注入風險。
    pub fn load_houses_by_owner(&self, owner_serial: u32) -> PersistenceResult<Vec<HouseRecord>> {
        self.db.execute_read(move |conn| {
            let mut house_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, house_serial, multi_id, half_width, half_length,
                           map_id, x, y, z, owner_serial, owner_account_id, name
                    FROM houses
                    WHERE owner_serial = ?1
                    ORDER BY house_id ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢擁有者房屋", e))?;

            let mut rows = house_stmt
                .query(params![i64::from(owner_serial)])
                .map_err(|e| PersistenceError::database("執行擁有者房屋查詢", e))?;

            let mut houses = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取擁有者房屋資料列", e))?
            {
                houses.push(parse_house_row(row)?);
            }

            if houses.is_empty() {
                return Ok(houses);
            }

            let mut access_map = load_access_map(conn)?;
            let mut lockdown_map = load_lockdown_map(conn)?;
            let mut secure_map = load_secure_map(conn)?;

            let mut comp_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, serial, kind, item_id,
                           offset_x, offset_y, offset_z, blocks_movement,
                           closed_item_id, open_item_id, open_offset_dx, open_offset_dy,
                           is_open, locked, lock_id, key_id, name
                    FROM house_components
                    WHERE house_id = ?1
                    ORDER BY kind ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢擁有者房屋組件", e))?;

            for house in &mut houses {
                let mut comp_rows = comp_stmt
                    .query(params![house.house_id as i64])
                    .map_err(|e| PersistenceError::database("執行擁有者房屋組件查詢", e))?;
                while let Some(row) = comp_rows
                    .next()
                    .map_err(|e| PersistenceError::database("讀取擁有者房屋組件列", e))?
                {
                    house.components.push(parse_component_row(row)?);
                }

                if let Some(entries) = access_map.remove(&house.house_id) {
                    house.access_list = entries;
                }
                if let Some(entries) = lockdown_map.remove(&house.house_id) {
                    house.lockdowns = entries;
                }
                if let Some(entries) = secure_map.remove(&house.house_id) {
                    house.secures = entries;
                }
            }

            Ok(houses)
        })
    }

    /// 依 `house_id` 載入單一房屋
    pub fn load_house(&self, house_id: u64) -> PersistenceResult<Option<HouseRecord>> {
        self.db.execute_read(|conn| {
            let mut house_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, house_serial, multi_id, half_width, half_length,
                           map_id, x, y, z, owner_serial, owner_account_id, name
                    FROM houses
                    WHERE house_id = ?1
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一房屋", e))?;

            let house_opt = house_stmt
                .query_row(params![house_id as i64], |row| Ok(parse_house_row(row)))
                .optional()
                .map_err(|e| PersistenceError::database("讀取單一房屋", e))?;

            let Some(house_res) = house_opt else {
                return Ok(None);
            };
            let mut house = house_res?;

            let mut comp_stmt = conn
                .prepare(
                    r#"
                    SELECT house_id, serial, kind, item_id,
                           offset_x, offset_y, offset_z, blocks_movement,
                           closed_item_id, open_item_id, open_offset_dx, open_offset_dy,
                           is_open, locked, lock_id, key_id, name
                    FROM house_components
                    WHERE house_id = ?1
                    ORDER BY kind ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一房屋組件", e))?;

            let mut comp_rows = comp_stmt
                .query(params![house_id as i64])
                .map_err(|e| PersistenceError::database("執行單一房屋組件查詢", e))?;
            while let Some(row) = comp_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取單一房屋組件列", e))?
            {
                house.components.push(parse_component_row(row)?);
            }

            let mut access_stmt = conn
                .prepare(
                    r#"
                    SELECT serial, role
                    FROM house_access_list
                    WHERE house_id = ?1
                    ORDER BY role ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一房屋授權名單", e))?;
            let mut access_rows = access_stmt
                .query(params![house_id as i64])
                .map_err(|e| PersistenceError::database("執行單一房屋授權名單查詢", e))?;
            while let Some(row) = access_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取單一房屋授權名單列", e))?
            {
                house.access_list.push(parse_access_row(row)?);
            }

            let mut lockdown_stmt = conn
                .prepare(
                    r#"
                    SELECT serial, locked_by
                    FROM house_lockdowns
                    WHERE house_id = ?1
                    ORDER BY serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一房屋 Lockdown 清單", e))?;
            let mut lockdown_rows = lockdown_stmt
                .query(params![house_id as i64])
                .map_err(|e| PersistenceError::database("執行單一房屋 Lockdown 查詢", e))?;
            while let Some(row) = lockdown_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取單一房屋 Lockdown 列", e))?
            {
                house.lockdowns.push(parse_lockdown_row(row)?);
            }

            let mut secure_stmt = conn
                .prepare(
                    r#"
                    SELECT serial, owner_serial
                    FROM house_secures
                    WHERE house_id = ?1
                    ORDER BY serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一房屋 Secure 清單", e))?;
            let mut secure_rows = secure_stmt
                .query(params![house_id as i64])
                .map_err(|e| PersistenceError::database("執行單一房屋 Secure 查詢", e))?;
            while let Some(row) = secure_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取單一房屋 Secure 列", e))?
            {
                house.secures.push(parse_secure_row(row)?);
            }

            Ok(Some(house))
        })
    }
}

fn parse_house_row(row: &rusqlite::Row<'_>) -> PersistenceResult<HouseRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 houses.{}", field), e)
    };
    let house_id = u64::try_from(row.get::<_, i64>(0).map_err(|e| db_err("house_id", e))?)
        .map_err(|e| PersistenceError::validation("house_id", &format!("無效 house_id: {}", e)))?;
    let house_serial = u32::try_from(
        row.get::<_, i64>(1)
            .map_err(|e| db_err("house_serial", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("house_serial", &format!("無效 house_serial: {}", e))
    })?;
    let multi_id = u16::try_from(row.get::<_, i64>(2).map_err(|e| db_err("multi_id", e))?)
        .map_err(|e| PersistenceError::validation("multi_id", &format!("無效 multi_id: {}", e)))?;
    let half_width = row.get::<_, i32>(3).map_err(|e| db_err("half_width", e))?;
    let half_length = row.get::<_, i32>(4).map_err(|e| db_err("half_length", e))?;
    let map_id = u8::try_from(row.get::<_, i64>(5).map_err(|e| db_err("map_id", e))?)
        .map_err(|e| PersistenceError::validation("map_id", &format!("無效 map_id: {}", e)))?;
    let x = row.get::<_, i32>(6).map_err(|e| db_err("x", e))?;
    let y = row.get::<_, i32>(7).map_err(|e| db_err("y", e))?;
    let z = i8::try_from(row.get::<_, i32>(8).map_err(|e| db_err("z", e))?)
        .map_err(|e| PersistenceError::validation("z", &format!("無效 z: {}", e)))?;
    let owner_serial = u32::try_from(
        row.get::<_, i64>(9)
            .map_err(|e| db_err("owner_serial", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("owner_serial", &format!("無效 owner_serial: {}", e))
    })?;
    let owner_account_id = row
        .get::<_, Option<String>>(10)
        .map_err(|e| db_err("owner_account_id", e))?;
    let name = row.get::<_, String>(11).map_err(|e| db_err("name", e))?;

    Ok(HouseRecord {
        house_id,
        house_serial,
        multi_id,
        half_width,
        half_length,
        map_id,
        x,
        y,
        z,
        owner_serial,
        owner_account_id,
        name,
        components: Vec::new(),
        access_list: Vec::new(),
        lockdowns: Vec::new(),
        secures: Vec::new(),
    })
}

fn parse_component_row(row: &rusqlite::Row<'_>) -> PersistenceResult<HouseComponentRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 house_components.{}", field), e)
    };
    let serial = u32::try_from(row.get::<_, i64>(1).map_err(|e| db_err("serial", e))?)
        .map_err(|e| PersistenceError::validation("serial", &format!("無效 serial: {}", e)))?;
    let kind_raw = u8::try_from(row.get::<_, i64>(2).map_err(|e| db_err("kind", e))?)
        .map_err(|e| PersistenceError::validation("kind", &format!("無效 kind: {}", e)))?;
    let kind = HouseComponentKind::from_code(kind_raw)
        .ok_or_else(|| PersistenceError::validation("kind", &format!("未知 kind: {}", kind_raw)))?;
    let item_id = u16::try_from(row.get::<_, i64>(3).map_err(|e| db_err("item_id", e))?)
        .map_err(|e| PersistenceError::validation("item_id", &format!("無效 item_id: {}", e)))?;
    let offset_x = row.get::<_, i32>(4).map_err(|e| db_err("offset_x", e))?;
    let offset_y = row.get::<_, i32>(5).map_err(|e| db_err("offset_y", e))?;
    let offset_z = i8::try_from(row.get::<_, i32>(6).map_err(|e| db_err("offset_z", e))?)
        .map_err(|e| PersistenceError::validation("offset_z", &format!("無效 offset_z: {}", e)))?;
    let blocks_movement = row
        .get::<_, i32>(7)
        .map_err(|e| db_err("blocks_movement", e))?
        != 0;
    let closed_item_id = u16::try_from(
        row.get::<_, i64>(8)
            .map_err(|e| db_err("closed_item_id", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("closed_item_id", &format!("無效 closed_item_id: {}", e))
    })?;
    let open_item_id = u16::try_from(
        row.get::<_, i64>(9)
            .map_err(|e| db_err("open_item_id", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("open_item_id", &format!("無效 open_item_id: {}", e))
    })?;
    let open_offset_dx = row
        .get::<_, i32>(10)
        .map_err(|e| db_err("open_offset_dx", e))?;
    let open_offset_dy = row
        .get::<_, i32>(11)
        .map_err(|e| db_err("open_offset_dy", e))?;
    let is_open = row.get::<_, i32>(12).map_err(|e| db_err("is_open", e))? != 0;
    let locked = row.get::<_, i32>(13).map_err(|e| db_err("locked", e))? != 0;
    let lock_id = u32::try_from(row.get::<_, i64>(14).map_err(|e| db_err("lock_id", e))?)
        .map_err(|e| PersistenceError::validation("lock_id", &format!("無效 lock_id: {}", e)))?;
    let key_id = u16::try_from(row.get::<_, i64>(15).map_err(|e| db_err("key_id", e))?)
        .map_err(|e| PersistenceError::validation("key_id", &format!("無效 key_id: {}", e)))?;
    let name = row.get::<_, String>(16).map_err(|e| db_err("name", e))?;

    Ok(HouseComponentRecord {
        serial,
        kind,
        item_id,
        offset_x,
        offset_y,
        offset_z,
        blocks_movement,
        closed_item_id,
        open_item_id,
        open_offset_dx,
        open_offset_dy,
        is_open,
        locked,
        lock_id,
        key_id,
        name,
    })
}

fn parse_access_row(row: &rusqlite::Row<'_>) -> PersistenceResult<HouseAccessEntryRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 house_access_list.{}", field), e)
    };
    let serial = u32::try_from(row.get::<_, i64>(0).map_err(|e| db_err("serial", e))?)
        .map_err(|e| PersistenceError::validation("serial", &format!("無效授權序列號: {}", e)))?;
    let role_raw = u8::try_from(row.get::<_, i64>(1).map_err(|e| db_err("role", e))?)
        .map_err(|e| PersistenceError::validation("role", &format!("無效授權角色: {}", e)))?;
    let role = HouseAccessRole::from_code(role_raw).ok_or_else(|| {
        PersistenceError::validation("role", &format!("未知授權角色: {}", role_raw))
    })?;
    Ok(HouseAccessEntryRecord { serial, role })
}

fn load_access_map(
    conn: &rusqlite::Connection,
) -> PersistenceResult<HashMap<u64, Vec<HouseAccessEntryRecord>>> {
    let mut stmt = conn
        .prepare(
            r#"
            SELECT house_id, serial, role
            FROM house_access_list
            ORDER BY house_id ASC, role ASC, serial ASC
            "#,
        )
        .map_err(|e| PersistenceError::database("查詢房屋授權名單", e))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| PersistenceError::database("執行房屋授權名單查詢", e))?;

    let mut access_map: HashMap<u64, Vec<HouseAccessEntryRecord>> = HashMap::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| PersistenceError::database("讀取房屋授權名單列", e))?
    {
        let house_id = u64::try_from(
            row.get::<_, i64>(0)
                .map_err(|e| PersistenceError::database("讀取 house_access_list.house_id", e))?,
        )
        .map_err(|e| PersistenceError::validation("house_id", &format!("無效 house_id: {}", e)))?;
        let serial = u32::try_from(
            row.get::<_, i64>(1)
                .map_err(|e| PersistenceError::database("讀取 house_access_list.serial", e))?,
        )
        .map_err(|e| PersistenceError::validation("serial", &format!("無效授權序列號: {}", e)))?;
        let role_raw = u8::try_from(
            row.get::<_, i64>(2)
                .map_err(|e| PersistenceError::database("讀取 house_access_list.role", e))?,
        )
        .map_err(|e| PersistenceError::validation("role", &format!("無效授權角色: {}", e)))?;
        let role = HouseAccessRole::from_code(role_raw).ok_or_else(|| {
            PersistenceError::validation("role", &format!("未知授權角色: {}", role_raw))
        })?;
        access_map
            .entry(house_id)
            .or_default()
            .push(HouseAccessEntryRecord { serial, role });
    }

    Ok(access_map)
}

fn parse_lockdown_row(row: &rusqlite::Row<'_>) -> PersistenceResult<HouseLockdownRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 house_lockdowns.{}", field), e)
    };
    let serial =
        u32::try_from(row.get::<_, i64>(0).map_err(|e| db_err("serial", e))?).map_err(|e| {
            PersistenceError::validation("serial", &format!("無效 Lockdown 序列號: {}", e))
        })?;
    let locked_by = u32::try_from(row.get::<_, i64>(1).map_err(|e| db_err("locked_by", e))?)
        .map_err(|e| {
            PersistenceError::validation("locked_by", &format!("無效操作者序列號: {}", e))
        })?;
    Ok(HouseLockdownRecord { serial, locked_by })
}

fn parse_secure_row(row: &rusqlite::Row<'_>) -> PersistenceResult<HouseSecureRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 house_secures.{}", field), e)
    };
    let serial =
        u32::try_from(row.get::<_, i64>(0).map_err(|e| db_err("serial", e))?).map_err(|e| {
            PersistenceError::validation("serial", &format!("無效 Secure 序列號: {}", e))
        })?;
    let owner_serial = u32::try_from(
        row.get::<_, i64>(1)
            .map_err(|e| db_err("owner_serial", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("owner_serial", &format!("無效操作者序列號: {}", e))
    })?;
    Ok(HouseSecureRecord {
        serial,
        owner_serial,
    })
}

fn load_lockdown_map(
    conn: &rusqlite::Connection,
) -> PersistenceResult<HashMap<u64, Vec<HouseLockdownRecord>>> {
    let mut stmt = conn
        .prepare(
            r#"
            SELECT house_id, serial, locked_by
            FROM house_lockdowns
            ORDER BY house_id ASC, serial ASC
            "#,
        )
        .map_err(|e| PersistenceError::database("查詢房屋 Lockdown 清單", e))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| PersistenceError::database("執行房屋 Lockdown 查詢", e))?;

    let mut map: HashMap<u64, Vec<HouseLockdownRecord>> = HashMap::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| PersistenceError::database("讀取房屋 Lockdown 列", e))?
    {
        let house_id = u64::try_from(
            row.get::<_, i64>(0)
                .map_err(|e| PersistenceError::database("讀取 house_lockdowns.house_id", e))?,
        )
        .map_err(|e| PersistenceError::validation("house_id", &format!("無效 house_id: {}", e)))?;
        let serial = u32::try_from(
            row.get::<_, i64>(1)
                .map_err(|e| PersistenceError::database("讀取 house_lockdowns.serial", e))?,
        )
        .map_err(|e| {
            PersistenceError::validation("serial", &format!("無效 Lockdown 序列號: {}", e))
        })?;
        let locked_by = u32::try_from(
            row.get::<_, i64>(2)
                .map_err(|e| PersistenceError::database("讀取 house_lockdowns.locked_by", e))?,
        )
        .map_err(|e| {
            PersistenceError::validation("locked_by", &format!("無效操作者序列號: {}", e))
        })?;
        map.entry(house_id)
            .or_default()
            .push(HouseLockdownRecord { serial, locked_by });
    }

    Ok(map)
}

fn load_secure_map(
    conn: &rusqlite::Connection,
) -> PersistenceResult<HashMap<u64, Vec<HouseSecureRecord>>> {
    let mut stmt = conn
        .prepare(
            r#"
            SELECT house_id, serial, owner_serial
            FROM house_secures
            ORDER BY house_id ASC, serial ASC
            "#,
        )
        .map_err(|e| PersistenceError::database("查詢房屋 Secure 清單", e))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| PersistenceError::database("執行房屋 Secure 查詢", e))?;

    let mut map: HashMap<u64, Vec<HouseSecureRecord>> = HashMap::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| PersistenceError::database("讀取房屋 Secure 列", e))?
    {
        let house_id = u64::try_from(
            row.get::<_, i64>(0)
                .map_err(|e| PersistenceError::database("讀取 house_secures.house_id", e))?,
        )
        .map_err(|e| PersistenceError::validation("house_id", &format!("無效 house_id: {}", e)))?;
        let serial = u32::try_from(
            row.get::<_, i64>(1)
                .map_err(|e| PersistenceError::database("讀取 house_secures.serial", e))?,
        )
        .map_err(|e| {
            PersistenceError::validation("serial", &format!("無效 Secure 序列號: {}", e))
        })?;
        let owner_serial = u32::try_from(
            row.get::<_, i64>(2)
                .map_err(|e| PersistenceError::database("讀取 house_secures.owner_serial", e))?,
        )
        .map_err(|e| {
            PersistenceError::validation("owner_serial", &format!("無效操作者序列號: {}", e))
        })?;
        map.entry(house_id).or_default().push(HouseSecureRecord {
            serial,
            owner_serial,
        });
    }

    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_house(house_id: u64) -> HouseRecord {
        HouseRecord {
            house_id,
            house_serial: 0x4000_1000 + house_id as u32,
            multi_id: 0x015E,
            half_width: 3,
            half_length: 3,
            map_id: 0,
            x: 1500,
            y: 1200,
            z: 0,
            owner_serial: 0x0000_0001,
            owner_account_id: Some("homeowner".to_string()),
            name: "Ardor House".to_string(),
            components: vec![
                HouseComponentRecord::simple(
                    0x4000_2001,
                    HouseComponentKind::Floor,
                    0x0006,
                    (0, 0, 0),
                    false,
                    "House Floor",
                ),
                HouseComponentRecord::simple(
                    0x4000_2002,
                    HouseComponentKind::Wall,
                    0x0008,
                    (1, 1, 0),
                    true,
                    "House Wall",
                ),
                HouseComponentRecord {
                    serial: 0x4000_2003,
                    kind: HouseComponentKind::Door,
                    item_id: 0x0685,
                    offset_x: 0,
                    offset_y: 3,
                    offset_z: 0,
                    blocks_movement: false,
                    closed_item_id: 0x0685,
                    open_item_id: 0x0686,
                    open_offset_dx: 0,
                    open_offset_dy: 1,
                    is_open: false,
                    locked: true,
                    lock_id: 42,
                    key_id: 0,
                    name: "House Door".to_string(),
                },
                HouseComponentRecord::simple(
                    0x4000_2004,
                    HouseComponentKind::Sign,
                    0x0B1A,
                    (0, 4, 0),
                    false,
                    "House Sign",
                ),
            ],
            access_list: vec![
                HouseAccessEntryRecord {
                    serial: 0x0000_0002,
                    role: HouseAccessRole::CoOwner,
                },
                HouseAccessEntryRecord {
                    serial: 0x0000_0003,
                    role: HouseAccessRole::Friend,
                },
                HouseAccessEntryRecord {
                    serial: 0x0000_0004,
                    role: HouseAccessRole::Ban,
                },
            ],
            lockdowns: vec![HouseLockdownRecord {
                serial: 0x4000_3001,
                locked_by: 0x0000_0001,
            }],
            secures: vec![HouseSecureRecord {
                serial: 0x4000_3002,
                owner_serial: 0x0000_0001,
            }],
        }
    }

    #[test]
    fn sqlite_house_store_roundtrip_and_delete() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let db_path = dir.path().join("houses.db");
        let store = SqliteHouseStore::open(&db_path).expect("open house store");

        let house = sample_house(1);
        store.save_house(&house).expect("save house");

        let loaded = store.load_houses().expect("load houses");
        assert_eq!(loaded, vec![house.clone()]);

        let single = store.load_house(1).expect("load single").expect("exists");
        assert_eq!(single, house);

        assert!(store.delete_house(1).expect("delete house"));
        assert!(store.load_houses().expect("load empty").is_empty());
    }

    #[test]
    fn load_houses_by_owner_filters_with_parameterized_query() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let db_path = dir.path().join("houses.db");
        let store = SqliteHouseStore::open(&db_path).expect("open house store");

        let mut owned = sample_house(1);
        owned.owner_serial = 0x0000_0ABC;
        let mut other = sample_house(2);
        other.owner_serial = 0x0000_0DEF;
        // 元件序列號全域唯一，避免與 `owned` 的元件衝突
        other.components.clear();

        store.save_house(&owned).expect("save owned house");
        store.save_house(&other).expect("save other house");

        let loaded = store
            .load_houses_by_owner(0x0000_0ABC)
            .expect("load houses by owner");
        assert_eq!(loaded, vec![owned]);

        let none = store
            .load_houses_by_owner(0x0000_0000)
            .expect("load empty owner");
        assert!(none.is_empty());
    }
}
