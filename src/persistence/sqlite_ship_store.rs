//! 船隻 SQLite 持久化映射
//!
//! 正規化保存 `ships` 與 `ship_components`，寫入與刪除皆以單一交易完成，
//! 確保船體與左右舷梯、舵手（Tillerman）等附屬組件在伺服器重啟後可完整重建。

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{OptionalExtension, params};

use crate::persistence::ship_persistence::{
    ShipComponentKind, ShipComponentRecord, ShipFacing, ShipRecord, ShipSpeed, ShipType,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS ships (
    ship_id INTEGER PRIMARY KEY NOT NULL CHECK (ship_id > 0),
    hull_serial INTEGER NOT NULL UNIQUE CHECK (hull_serial >= 0),
    ship_type INTEGER NOT NULL CHECK (ship_type BETWEEN 0 AND 5),
    multi_id INTEGER NOT NULL CHECK (multi_id >= 0),
    facing INTEGER NOT NULL CHECK (facing IN (0, 2, 4, 6)),
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL,
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    owner_account_id TEXT,
    co_owners_json TEXT NOT NULL DEFAULT '[]',
    name TEXT NOT NULL,
    anchored INTEGER NOT NULL CHECK (anchored IN (0, 1)),
    speed INTEGER NOT NULL CHECK (speed BETWEEN 0 AND 3),
    target_heading INTEGER NOT NULL CHECK (target_heading IN (0, 2, 4, 6))
);

CREATE TABLE IF NOT EXISTS ship_components (
    ship_id INTEGER NOT NULL REFERENCES ships(ship_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL UNIQUE CHECK (serial >= 0),
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 3),
    item_id INTEGER NOT NULL CHECK (item_id >= 0),
    offset_x INTEGER NOT NULL,
    offset_y INTEGER NOT NULL,
    offset_z INTEGER NOT NULL,
    locked INTEGER NOT NULL CHECK (locked IN (0, 1)),
    is_open INTEGER NOT NULL CHECK (is_open IN (0, 1)),
    key_id INTEGER NOT NULL CHECK (key_id >= 0),
    name TEXT NOT NULL,
    PRIMARY KEY (ship_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_ships_owner_serial
    ON ships (owner_serial);
CREATE INDEX IF NOT EXISTS idx_ship_components_ship_id
    ON ship_components (ship_id);
"#;

/// SQLite 船隻聚合儲存
#[derive(Debug, Clone)]
pub struct SqliteShipStore {
    db: SqliteDb,
}

impl SqliteShipStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化船隻資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立船隻儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 初始化船隻相關資料表與索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化船隻資料表 Schema", e))
        })
    }

    /// 單一交易儲存或更新船隻與其所有附屬組件
    pub fn save_ship(&self, ship: &ShipRecord) -> PersistenceResult<()> {
        if ship.ship_id == 0 {
            return Err(PersistenceError::validation("ship_id", "ship_id 不可為 0"));
        }
        let co_owners_json = serde_json::to_string(&ship.co_owners)
            .map_err(|e| PersistenceError::serialization("co_owners", e))?;

        let ship = ship.clone();
        self.db.execute_write(move |conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| PersistenceError::database("開啟儲存船隻交易", e))?;

            tx.execute(
                r#"
                INSERT INTO ships (
                    ship_id, hull_serial, ship_type, multi_id, facing,
                    map_id, x, y, z, owner_serial, owner_account_id,
                    co_owners_json, name, anchored, speed, target_heading
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                ON CONFLICT(ship_id) DO UPDATE SET
                    hull_serial = excluded.hull_serial,
                    ship_type = excluded.ship_type,
                    multi_id = excluded.multi_id,
                    facing = excluded.facing,
                    map_id = excluded.map_id,
                    x = excluded.x,
                    y = excluded.y,
                    z = excluded.z,
                    owner_serial = excluded.owner_serial,
                    owner_account_id = excluded.owner_account_id,
                    co_owners_json = excluded.co_owners_json,
                    name = excluded.name,
                    anchored = excluded.anchored,
                    speed = excluded.speed,
                    target_heading = excluded.target_heading
                "#,
                params![
                    ship.ship_id as i64,
                    i64::from(ship.hull_serial),
                    i64::from(ship.ship_type.as_code()),
                    i64::from(ship.multi_id),
                    i64::from(ship.facing.as_u8()),
                    i64::from(ship.map_id),
                    ship.x,
                    ship.y,
                    i32::from(ship.z),
                    i64::from(ship.owner_serial),
                    ship.owner_account_id.as_deref(),
                    co_owners_json,
                    ship.name,
                    i32::from(ship.anchored),
                    i64::from(ship.speed.as_code()),
                    i64::from(ship.target_heading.as_u8()),
                ],
            )
            .map_err(|e| PersistenceError::database("寫入 ships 資料列", e))?;

            tx.execute(
                "DELETE FROM ship_components WHERE ship_id = ?1",
                params![ship.ship_id as i64],
            )
            .map_err(|e| PersistenceError::database("清除舊船隻組件", e))?;

            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO ship_components (
                            ship_id, serial, kind, item_id,
                            offset_x, offset_y, offset_z,
                            locked, is_open, key_id, name
                        )
                        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備寫入 ship_components", e))?;

                for comp in &ship.components {
                    stmt.execute(params![
                        ship.ship_id as i64,
                        i64::from(comp.serial),
                        i64::from(comp.kind.as_code()),
                        i64::from(comp.item_id),
                        comp.offset_x,
                        comp.offset_y,
                        i32::from(comp.offset_z),
                        i32::from(comp.locked),
                        i32::from(comp.is_open),
                        i64::from(comp.key_id),
                        comp.name,
                    ])
                    .map_err(|e| PersistenceError::database("寫入船隻附屬組件", e))?;
                }
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交船隻寫入交易", e))?;
            Ok(())
        })
    }

    /// 刪除指定船隻（`ON DELETE CASCADE` 一併刪除附屬組件）
    pub fn delete_ship(&self, ship_id: u64) -> PersistenceResult<bool> {
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM ships WHERE ship_id = ?1",
                    params![ship_id as i64],
                )
                .map_err(|e| PersistenceError::database("刪除船隻紀錄", e))?;
            Ok(affected > 0)
        })
    }

    /// 刪除指定擁有者的所有船隻（`ON DELETE CASCADE` 一併刪除附屬組件）
    pub fn delete_ships_by_owner(&self, owner_serial: u32) -> PersistenceResult<usize> {
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM ships WHERE owner_serial = ?1",
                    params![i64::from(owner_serial)],
                )
                .map_err(|e| PersistenceError::database("刪除擁有者船隻紀錄", e))?;
            Ok(affected)
        })
    }

    /// 載入所有已儲存之船隻與附屬組件
    pub fn load_ships(&self) -> PersistenceResult<Vec<ShipRecord>> {
        self.db.execute_read(|conn| {
            let mut ship_stmt = conn
                .prepare(
                    r#"
                    SELECT ship_id, hull_serial, ship_type, multi_id, facing,
                           map_id, x, y, z, owner_serial, owner_account_id,
                           co_owners_json, name, anchored, speed, target_heading
                    FROM ships
                    ORDER BY ship_id ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢所有船隻", e))?;

            let mut rows = ship_stmt
                .query([])
                .map_err(|e| PersistenceError::database("執行船隻查詢", e))?;

            let mut ships = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取船隻資料列", e))?
            {
                ships.push(parse_ship_row(row)?);
            }

            if ships.is_empty() {
                return Ok(ships);
            }

            let mut comp_stmt = conn
                .prepare(
                    r#"
                    SELECT ship_id, serial, kind, item_id,
                           offset_x, offset_y, offset_z,
                           locked, is_open, key_id, name
                    FROM ship_components
                    ORDER BY ship_id ASC, kind ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢船隻附屬組件", e))?;

            let mut comp_rows = comp_stmt
                .query([])
                .map_err(|e| PersistenceError::database("執行船隻組件查詢", e))?;

            let mut comp_map: HashMap<u64, Vec<ShipComponentRecord>> = HashMap::new();
            while let Some(row) = comp_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取船隻組件資料列", e))?
            {
                let ship_id =
                    u64::try_from(row.get::<_, i64>(0).map_err(|e| {
                        PersistenceError::database("讀取 ship_components.ship_id", e)
                    })?)
                    .map_err(|e| {
                        PersistenceError::validation("ship_id", &format!("無效 ship_id: {}", e))
                    })?;
                let comp = parse_component_row(row)?;
                comp_map.entry(ship_id).or_default().push(comp);
            }

            for ship in &mut ships {
                if let Some(comps) = comp_map.remove(&ship.ship_id) {
                    ship.components = comps;
                }
            }

            Ok(ships)
        })
    }

    /// 依 `ship_id` 載入單一船隻
    pub fn load_ship(&self, ship_id: u64) -> PersistenceResult<Option<ShipRecord>> {
        self.db.execute_read(|conn| {
            let mut ship_stmt = conn
                .prepare(
                    r#"
                    SELECT ship_id, hull_serial, ship_type, multi_id, facing,
                           map_id, x, y, z, owner_serial, owner_account_id,
                           co_owners_json, name, anchored, speed, target_heading
                    FROM ships
                    WHERE ship_id = ?1
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一船隻", e))?;

            let ship_opt = ship_stmt
                .query_row(params![ship_id as i64], |row| Ok(parse_ship_row(row)))
                .optional()
                .map_err(|e| PersistenceError::database("讀取單一船隻", e))?;

            let Some(ship_res) = ship_opt else {
                return Ok(None);
            };
            let mut ship = ship_res?;

            let mut comp_stmt = conn
                .prepare(
                    r#"
                    SELECT ship_id, serial, kind, item_id,
                           offset_x, offset_y, offset_z,
                           locked, is_open, key_id, name
                    FROM ship_components
                    WHERE ship_id = ?1
                    ORDER BY kind ASC, serial ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("查詢單一船隻組件", e))?;

            let mut comp_rows = comp_stmt
                .query(params![ship_id as i64])
                .map_err(|e| PersistenceError::database("執行單一船隻組件查詢", e))?;
            while let Some(row) = comp_rows
                .next()
                .map_err(|e| PersistenceError::database("讀取單一船隻組件列", e))?
            {
                ship.components.push(parse_component_row(row)?);
            }

            Ok(Some(ship))
        })
    }
}

fn parse_ship_row(row: &rusqlite::Row<'_>) -> PersistenceResult<ShipRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 ships.{}", field), e)
    };
    let ship_id = u64::try_from(row.get::<_, i64>(0).map_err(|e| db_err("ship_id", e))?)
        .map_err(|e| PersistenceError::validation("ship_id", &format!("無效 ship_id: {}", e)))?;
    let hull_serial = u32::try_from(row.get::<_, i64>(1).map_err(|e| db_err("hull_serial", e))?)
        .map_err(|e| {
            PersistenceError::validation("hull_serial", &format!("無效 hull_serial: {}", e))
        })?;
    let ship_type_raw = u8::try_from(row.get::<_, i64>(2).map_err(|e| db_err("ship_type", e))?)
        .map_err(|e| {
            PersistenceError::validation("ship_type", &format!("無效 ship_type: {}", e))
        })?;
    let ship_type = ShipType::from_code(ship_type_raw).ok_or_else(|| {
        PersistenceError::validation("ship_type", &format!("未知 ship_type: {}", ship_type_raw))
    })?;
    let multi_id = u16::try_from(row.get::<_, i64>(3).map_err(|e| db_err("multi_id", e))?)
        .map_err(|e| PersistenceError::validation("multi_id", &format!("無效 multi_id: {}", e)))?;
    let facing_raw = u8::try_from(row.get::<_, i64>(4).map_err(|e| db_err("facing", e))?)
        .map_err(|e| PersistenceError::validation("facing", &format!("無效 facing: {}", e)))?;
    let facing = ShipFacing::from_u8(facing_raw).ok_or_else(|| {
        PersistenceError::validation("facing", &format!("未知 facing: {}", facing_raw))
    })?;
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
    let co_owners_json = row
        .get::<_, String>(11)
        .map_err(|e| db_err("co_owners_json", e))?;
    let co_owners: Vec<u32> = serde_json::from_str(&co_owners_json)
        .map_err(|e| PersistenceError::serialization("co_owners", e))?;
    let name = row.get::<_, String>(12).map_err(|e| db_err("name", e))?;
    let anchored = row.get::<_, i32>(13).map_err(|e| db_err("anchored", e))? != 0;
    let speed_raw = u8::try_from(row.get::<_, i64>(14).map_err(|e| db_err("speed", e))?)
        .map_err(|e| PersistenceError::validation("speed", &format!("無效 speed: {}", e)))?;
    let speed = ShipSpeed::from_code(speed_raw).ok_or_else(|| {
        PersistenceError::validation("speed", &format!("未知 speed: {}", speed_raw))
    })?;
    let target_heading_raw = u8::try_from(
        row.get::<_, i64>(15)
            .map_err(|e| db_err("target_heading", e))?,
    )
    .map_err(|e| {
        PersistenceError::validation("target_heading", &format!("無效 target_heading: {}", e))
    })?;
    let target_heading = ShipFacing::from_u8(target_heading_raw).ok_or_else(|| {
        PersistenceError::validation(
            "target_heading",
            &format!("未知 target_heading: {}", target_heading_raw),
        )
    })?;

    Ok(ShipRecord {
        ship_id,
        hull_serial,
        ship_type,
        multi_id,
        facing,
        map_id,
        x,
        y,
        z,
        owner_serial,
        owner_account_id,
        co_owners,
        name,
        anchored,
        speed,
        target_heading,
        components: Vec::new(),
    })
}

fn parse_component_row(row: &rusqlite::Row<'_>) -> PersistenceResult<ShipComponentRecord> {
    let db_err = |field: &str, e: rusqlite::Error| {
        PersistenceError::database(&format!("讀取 ship_components.{}", field), e)
    };
    let serial = u32::try_from(row.get::<_, i64>(1).map_err(|e| db_err("serial", e))?)
        .map_err(|e| PersistenceError::validation("serial", &format!("無效 serial: {}", e)))?;
    let kind_raw = u8::try_from(row.get::<_, i64>(2).map_err(|e| db_err("kind", e))?)
        .map_err(|e| PersistenceError::validation("kind", &format!("無效 kind: {}", e)))?;
    let kind = ShipComponentKind::from_code(kind_raw)
        .ok_or_else(|| PersistenceError::validation("kind", &format!("未知 kind: {}", kind_raw)))?;
    let item_id = u16::try_from(row.get::<_, i64>(3).map_err(|e| db_err("item_id", e))?)
        .map_err(|e| PersistenceError::validation("item_id", &format!("無效 item_id: {}", e)))?;
    let offset_x = row.get::<_, i32>(4).map_err(|e| db_err("offset_x", e))?;
    let offset_y = row.get::<_, i32>(5).map_err(|e| db_err("offset_y", e))?;
    let offset_z = i8::try_from(row.get::<_, i32>(6).map_err(|e| db_err("offset_z", e))?)
        .map_err(|e| PersistenceError::validation("offset_z", &format!("無效 offset_z: {}", e)))?;
    let locked = row.get::<_, i32>(7).map_err(|e| db_err("locked", e))? != 0;
    let is_open = row.get::<_, i32>(8).map_err(|e| db_err("is_open", e))? != 0;
    let key_id = u16::try_from(row.get::<_, i64>(9).map_err(|e| db_err("key_id", e))?)
        .map_err(|e| PersistenceError::validation("key_id", &format!("無效 key_id: {}", e)))?;
    let name = row.get::<_, String>(10).map_err(|e| db_err("name", e))?;

    Ok(ShipComponentRecord {
        serial,
        kind,
        item_id,
        offset_x,
        offset_y,
        offset_z,
        locked,
        is_open,
        key_id,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ship(ship_id: u64) -> ShipRecord {
        ShipRecord {
            ship_id,
            hull_serial: 0x4000_1000 + ship_id as u32,
            ship_type: ShipType::Small,
            multi_id: ShipType::Small.default_multi_id(ShipFacing::North),
            facing: ShipFacing::North,
            map_id: 0,
            x: 2500,
            y: 1200,
            z: -5,
            owner_serial: 0x0000_0001,
            owner_account_id: Some("captain".to_string()),
            co_owners: vec![0x0000_0002],
            name: "SS Ardor".to_string(),
            anchored: true,
            speed: ShipSpeed::Stop,
            target_heading: ShipFacing::North,
            components: vec![
                ShipComponentRecord {
                    serial: 0x4000_2001,
                    kind: ShipComponentKind::LeftPlank,
                    item_id: 0x3EB1,
                    offset_x: -2,
                    offset_y: 0,
                    offset_z: 0,
                    locked: true,
                    is_open: false,
                    key_id: 42,
                    name: "Left Plank".to_string(),
                },
                ShipComponentRecord {
                    serial: 0x4000_2002,
                    kind: ShipComponentKind::RightPlank,
                    item_id: 0x3EB2,
                    offset_x: 2,
                    offset_y: 0,
                    offset_z: 0,
                    locked: true,
                    is_open: false,
                    key_id: 42,
                    name: "Right Plank".to_string(),
                },
                ShipComponentRecord {
                    serial: 0x4000_2003,
                    kind: ShipComponentKind::Tillerman,
                    item_id: 0x3E4E,
                    offset_x: 0,
                    offset_y: -4,
                    offset_z: 0,
                    locked: false,
                    is_open: false,
                    key_id: 0,
                    name: "Tillerman".to_string(),
                },
            ],
        }
    }

    #[test]
    fn sqlite_ship_store_roundtrip_and_delete() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let db_path = dir.path().join("ships.db");
        let store = SqliteShipStore::open(&db_path).expect("open ship store");

        let ship = sample_ship(1);
        store.save_ship(&ship).expect("save ship");

        let loaded = store.load_ships().expect("load ships");
        assert_eq!(loaded, vec![ship.clone()]);

        let single = store.load_ship(1).expect("load single").expect("exists");
        assert_eq!(single, ship);

        assert!(store.delete_ship(1).expect("delete ship"));
        assert!(store.load_ships().expect("load empty").is_empty());
    }
}
