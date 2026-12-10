//! 已刪除角色「清空全部信息」服務
//!
//! 管理後台僅允許對已軟刪除的角色執行清空；本服務負責：
//! 1. 依角色持久化實體 ID 查找帳號角色紀錄並驗證軟刪除狀態。
//! 2. 清理角色實體存檔（屬性、技能、座標與背包／銀行物品快照）。
//! 3. 清理名下房屋（含附屬組件、Lockdown／Secure 容器關聯）、船隻與獸欄寵物。
//! 4. 刪除任務進度與帳號角色紀錄，避免留下孤兒資料。
//!
//! 架構邊界：本服務不持有、也不鎖定 Bevy ECS `World`；所有阻塞式 SQLite
//! 操作皆包裝於 [`tokio::task::spawn_blocking`]。HTTP Handler 僅透過本服務
//! 執行清空，寫入類請求由全域稽核中介層自動記錄。

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::Serialize;
use thiserror::Error;

use crate::persistence::{
    AccountStore, EntityStore, PersistenceError, QuestStore, SqliteHouseStore, SqliteShipStore,
    StableStore,
};

use super::character_service::{
    character_serial_from_components, owner_serial_for_character_id,
    persisted_item_count_from_components,
};

/// 角色清空失敗原因
#[derive(Debug, Error)]
pub enum CharacterCleanupError {
    /// 找不到指定角色
    #[error("找不到角色 {character_id}")]
    NotFound {
        /// 角色持久化實體 ID
        character_id: u64,
    },

    /// 角色尚未進入軟刪除狀態
    #[error("角色「{name}」尚未刪除，禁止清空全部信息")]
    NotDeleted {
        /// 角色名稱
        name: String,
    },

    /// 持久化層錯誤
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// 背景阻塞任務失敗
    #[error("角色清空背景任務失敗：{message}")]
    TaskJoin {
        /// 底層錯誤訊息
        message: String,
    },
}

/// 角色清空結果摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CharacterCleanupSummary {
    /// 角色持久化實體 ID
    pub character_id: u64,
    /// 角色名稱
    pub character_name: String,
    /// 所屬帳號名稱
    pub account_name: String,
    /// 是否移除角色實體存檔
    pub entity_data_removed: bool,
    /// 是否移除帳號下的角色紀錄
    pub character_record_removed: bool,
    /// 移除的背包／銀行／裝備物品快照件數
    pub inventory_items_removed: usize,
    /// 移除的房屋數
    pub houses_removed: usize,
    /// 移除的房屋附屬組件數
    pub house_components_removed: usize,
    /// 移除的房屋 Lockdown 容器關聯數
    pub house_lockdowns_removed: usize,
    /// 移除的房屋 Secure 容器關聯數
    pub house_secures_removed: usize,
    /// 移除的船隻數
    pub ships_removed: usize,
    /// 移除的獸欄寵物數
    pub stabled_pets_removed: usize,
    /// 是否清除任務進度資料
    pub quest_data_cleared: bool,
}

/// 清理角色「全部信息」服務
#[derive(Clone)]
pub struct CharacterCleanupService {
    account_store: Arc<dyn AccountStore>,
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
    ship_store: Arc<SqliteShipStore>,
    stable_store: Arc<dyn StableStore>,
    quest_store: Option<Arc<dyn QuestStore>>,
}

impl CharacterCleanupService {
    /// 建立角色清空服務；`quest_store` 未掛載時略過任務進度清理。
    pub fn new(
        account_store: Arc<dyn AccountStore>,
        entity_store: Arc<dyn EntityStore>,
        house_store: Arc<SqliteHouseStore>,
        ship_store: Arc<SqliteShipStore>,
        stable_store: Arc<dyn StableStore>,
        quest_store: Option<Arc<dyn QuestStore>>,
    ) -> Self {
        Self {
            account_store,
            entity_store,
            house_store,
            ship_store,
            stable_store,
            quest_store,
        }
    }

    /// 清空指定「已刪除」角色的全部持久化資料
    ///
    /// 未標記為刪除的角色一律回傳 [`CharacterCleanupError::NotDeleted`]；
    /// 是否在線由呼叫端先行以 ECS 線上清單檢查，本服務不接觸 `World`。
    pub async fn purge_deleted_character(
        &self,
        character_id: u64,
    ) -> Result<CharacterCleanupSummary, CharacterCleanupError> {
        let lookup_store = Arc::clone(&self.account_store);
        let resolved = tokio::task::spawn_blocking(move || {
            lookup_store.find_character_by_entity_id(character_id)
        })
        .await
        .map_err(|error| CharacterCleanupError::TaskJoin {
            message: error.to_string(),
        })?
        .map_err(CharacterCleanupError::Persistence)?;

        let Some((account_name, character)) = resolved else {
            return Err(CharacterCleanupError::NotFound { character_id });
        };

        if !character.deleted {
            return Err(CharacterCleanupError::NotDeleted {
                name: character.name,
            });
        }

        let account_store = Arc::clone(&self.account_store);
        let entity_store = Arc::clone(&self.entity_store);
        let house_store = Arc::clone(&self.house_store);
        let ship_store = Arc::clone(&self.ship_store);
        let stable_store = Arc::clone(&self.stable_store);
        let character_name = character.name;
        let character_record_name = character_name.clone();
        let summary_account = account_name.clone();

        let (summary, quest_serial) = tokio::task::spawn_blocking(move || {
            purge_deleted_character_blocking(
                account_store,
                entity_store,
                house_store,
                ship_store,
                stable_store,
                character_id,
                summary_account,
                character_name,
                character_record_name,
            )
        })
        .await
        .map_err(|error| CharacterCleanupError::TaskJoin {
            message: error.to_string(),
        })?
        .map_err(CharacterCleanupError::Persistence)?;

        let quest_data_cleared = match (&self.quest_store, quest_serial) {
            (Some(store), Some(serial)) => {
                store
                    .delete_player_data(serial)
                    .await
                    .map_err(CharacterCleanupError::Persistence)?;
                true
            }
            _ => false,
        };

        Ok(CharacterCleanupSummary {
            quest_data_cleared,
            ..summary
        })
    }
}

impl std::fmt::Debug for CharacterCleanupService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CharacterCleanupService")
            .field("entity_store", &self.entity_store)
            .field("house_store", &self.house_store)
            .field("ship_store", &self.ship_store)
            .field("stable_store", &self.stable_store)
            .field("quest_store_configured", &self.quest_store.is_some())
            .finish()
    }
}

/// 阻塞式清空流程（不含非同步任務進度刪除）
#[allow(clippy::too_many_arguments)]
fn purge_deleted_character_blocking(
    account_store: Arc<dyn AccountStore>,
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
    ship_store: Arc<SqliteShipStore>,
    stable_store: Arc<dyn StableStore>,
    character_id: u64,
    account_name: String,
    character_name: String,
    character_record_name: String,
) -> Result<(CharacterCleanupSummary, Option<u32>), PersistenceError> {
    let entity_data = match entity_store.load_entity_data(character_id) {
        Ok(data) => Some(data),
        Err(error) if error.is_not_found() => None,
        Err(error) => return Err(error),
    };

    let mut owner_serials = BTreeSet::new();
    owner_serials.insert(owner_serial_for_character_id(character_id));

    let mut inventory_items_removed = 0usize;
    let mut quest_serial = None;
    if let Some(data) = &entity_data {
        inventory_items_removed = persisted_item_count_from_components(&data.components);
        if let Some(serial) = character_serial_from_components(&data.components)
            && serial != 0
        {
            owner_serials.insert(serial);
            quest_serial = Some(serial);
        }
    }
    if quest_serial.is_none() {
        quest_serial = Some(owner_serial_for_character_id(character_id));
    }

    let entity_data_removed = entity_data.is_some();
    // 即使 `entities` 主列已缺失（歷史孤兒組件），仍須顯式清除該角色的組件列
    entity_store.delete_entity(character_id)?;

    let mut houses_removed = 0usize;
    let mut house_components_removed = 0usize;
    let mut house_lockdowns_removed = 0usize;
    let mut house_secures_removed = 0usize;
    let mut deleted_house_ids = BTreeSet::new();

    for serial in &owner_serials {
        for house in house_store.load_houses_by_owner(*serial)? {
            if !deleted_house_ids.insert(house.house_id) {
                continue;
            }

            house_components_removed += house.components.len();
            house_lockdowns_removed += house.lockdowns.len();
            house_secures_removed += house.secures.len();
            if house_store.delete_house(house.house_id)? {
                houses_removed += 1;
            }
        }
    }

    let mut ships_removed = 0usize;
    let mut stabled_pets_removed = 0usize;
    for serial in &owner_serials {
        ships_removed += ship_store.delete_ships_by_owner(*serial)?;
        stabled_pets_removed += stable_store.delete_owner_pets(*serial)?;
    }

    let character_record_removed =
        account_store.delete_character_permanently(&account_name, &character_record_name)?;

    Ok((
        CharacterCleanupSummary {
            character_id,
            character_name,
            account_name,
            entity_data_removed,
            character_record_removed,
            inventory_items_removed,
            houses_removed,
            house_components_removed,
            house_lockdowns_removed,
            house_secures_removed,
            ships_removed,
            stabled_pets_removed,
            quest_data_cleared: false,
        },
        quest_serial,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Path;

    use bevy_ecs::prelude::*;
    use glam::Vec3;

    use crate::core::ecs::components::{Player, Transform};
    use crate::persistence::{
        HouseRecord, SqliteAccountStore, SqliteDb, SqliteEntityStore, SqliteHouseStore,
        SqliteShipStore, SqliteStableStore,
    };
    use crate::web_admin::character_service::owner_serial_for_character_id;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Stores {
        account: Arc<SqliteAccountStore>,
        entity: Arc<SqliteEntityStore>,
        house: Arc<SqliteHouseStore>,
        service: CharacterCleanupService,
    }

    fn build_stores(dir: &Path) -> Result<Stores, Box<dyn std::error::Error>> {
        let account = Arc::new(SqliteAccountStore::open(dir.join("accounts.db"))?);
        let entity = Arc::new(SqliteEntityStore::open(dir.join("entities.db"))?);
        let house = Arc::new(SqliteHouseStore::open(dir.join("houses.db"))?);
        let ship = Arc::new(SqliteShipStore::open(dir.join("ships.db"))?);
        let stable = Arc::new(SqliteStableStore::from_db(SqliteDb::open(
            dir.join("stable.db"),
        )?)?);

        let service = CharacterCleanupService::new(
            Arc::clone(&account) as Arc<dyn AccountStore>,
            Arc::clone(&entity) as Arc<dyn EntityStore>,
            Arc::clone(&house),
            ship,
            stable as Arc<dyn StableStore>,
            None,
        );

        Ok(Stores {
            account,
            entity,
            house,
            service,
        })
    }

    fn seed_character(
        account: &SqliteAccountStore,
        entity: &SqliteEntityStore,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        account.create_account("hero", "password123", "hero@example.com")?;
        let mut world = World::new();
        let entity_id = world
            .spawn((
                Transform::new(Vec3::new(1438.0, 1695.0, 0.0), 0, 0),
                Player::new("hero", "Hero", 7),
            ))
            .id();
        let character_id = entity_id.to_bits();
        entity.save_entity(entity_id, &world)?;
        account.create_character("hero", "Hero", character_id)?;
        Ok(character_id)
    }

    fn sample_house(house_id: u64, owner_serial: u32) -> HouseRecord {
        HouseRecord {
            house_id,
            house_serial: 0x4000_0000 + house_id as u32,
            multi_id: 0x015E,
            half_width: 3,
            half_length: 3,
            map_id: 0,
            x: 1500,
            y: 1200,
            z: 0,
            owner_serial,
            owner_account_id: Some("hero".to_string()),
            name: format!("House {house_id}"),
            components: Vec::new(),
            access_list: Vec::new(),
            lockdowns: Vec::new(),
            secures: Vec::new(),
        }
    }

    #[tokio::test]
    async fn purge_rejects_character_that_is_not_deleted() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stores = build_stores(dir.path())?;
        let character_id = seed_character(&stores.account, &stores.entity)?;

        let error = stores
            .service
            .purge_deleted_character(character_id)
            .await
            .err()
            .ok_or("未刪除角色應被拒絕")?;

        assert!(matches!(error, CharacterCleanupError::NotDeleted { .. }));
        assert_eq!(
            stores.account.get_characters("hero", true)?.len(),
            1,
            "拒絕清空時不得移除角色紀錄"
        );
        Ok(())
    }

    #[tokio::test]
    async fn purge_deleted_character_clears_entity_house_and_record() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stores = build_stores(dir.path())?;
        let character_id = seed_character(&stores.account, &stores.entity)?;
        let owner_serial = owner_serial_for_character_id(character_id);
        stores.house.save_house(&sample_house(1, owner_serial))?;
        stores.account.delete_character("hero", "Hero")?;

        let summary = stores.service.purge_deleted_character(character_id).await?;

        assert_eq!(summary.character_id, character_id);
        assert_eq!(summary.character_name, "Hero");
        assert_eq!(summary.account_name, "hero");
        assert!(summary.entity_data_removed);
        assert!(summary.character_record_removed);
        assert_eq!(summary.houses_removed, 1);
        assert!(!summary.quest_data_cleared);
        assert!(
            stores.entity.load_entity_data(character_id).is_err(),
            "角色實體存檔應已移除"
        );
        assert!(
            stores.account.get_characters("hero", true)?.is_empty(),
            "帳號角色紀錄應已永久刪除"
        );
        assert!(
            stores.house.load_houses_by_owner(owner_serial)?.is_empty(),
            "名下房屋應已移除"
        );
        Ok(())
    }

    #[tokio::test]
    async fn purge_deleted_character_clears_orphan_components_without_entity_row() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stores = build_stores(dir.path())?;
        let character_id = seed_character(&stores.account, &stores.entity)?;
        stores.account.delete_character("hero", "Hero")?;

        // 模擬歷史遺留：entities 主列已不存在，只剩 entity_components 孤兒組件
        {
            let conn = rusqlite::Connection::open(stores.entity.db().path())?;
            conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
            conn.execute(
                "DELETE FROM entities WHERE entity_id = ?1",
                [character_id as i64],
            )?;
        }

        let summary = stores.service.purge_deleted_character(character_id).await?;
        assert!(!summary.entity_data_removed, "主列不存在時不應回報已移除實體資料");
        assert!(summary.character_record_removed);

        let leftovers: i64 = stores.entity.db().execute_read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM entity_components WHERE entity_id = ?1",
                [character_id as i64],
                |row| row.get(0),
            )
            .map_err(|e| crate::persistence::PersistenceError::database("查詢殘留組件", e))
        })?;
        assert_eq!(leftovers, 0, "清空角色後不得殘留組件列");
        Ok(())
    }
}
