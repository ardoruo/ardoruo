//! 全服房屋狀態彙整與違規房屋強制拆除服務（`T3.4.1`）
//!
//! 本服務負責 Web 管理後台所需的房屋財產視圖：
//! 1. 自 [`SqliteHouseStore`] 讀取全服房屋紀錄。
//! 2. 經 [`EntityStore`] 解析屋主角色名稱（離線亦可）。
//! 3. 彙整座標、Multi 類型、老化／衰敗狀態、Lockdown 與 Secure 數量。
//! 4. 透過 [`AdminBridge`] 派發強制拆除指令，並於 ECS 完成回收後刪除 SQLite 紀錄。
//!
//! 架構邊界：
//! - 本服務不持有、也不鎖定 Bevy ECS `World`；ECS 拆除一律經有界命令通道。
//! - 所有阻塞式 SQLite 與組件反序列化皆在
//!   [`tokio::task::spawn_blocking`] 內執行，不阻塞非同步執行器。
//!
//! `[待確認規格]`：房屋老化／衰敗狀態目前尚未持久化於 `houses` 資料表，
//! 因此一律回報 [`HouseAgingState::Unknown`]，待後續房屋老化任務補齊。

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::persistence::{EntityStore, HouseRecord, PersistenceError, SqliteHouseStore};

use super::bridge::{AdminBridge, AdminBridgeError, DemolishHouseOutcome};
use super::character_service::{HouseAgingState, owner_serial_for_character_id};

/// 全服房屋列表查詢條件（供 `GET /api/v1/houses` 使用）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HouseListFilter {
    /// 僅列出指定屋主網絡序列號
    pub owner_serial: Option<u32>,
    /// 僅列出指定地圖
    pub map_id: Option<u8>,
    /// 僅列出指定老化狀態
    pub aging_state: Option<HouseAgingState>,
}

impl HouseListFilter {
    fn matches(&self, house: &AdminHouseSummary) -> bool {
        if self
            .owner_serial
            .is_some_and(|owner_serial| owner_serial != house.owner_serial)
        {
            return false;
        }
        if self.map_id.is_some_and(|map_id| map_id != house.map_id) {
            return false;
        }
        if self
            .aging_state
            .is_some_and(|aging_state| aging_state != house.aging_state)
        {
            return false;
        }
        true
    }
}

/// 全服房屋摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminHouseSummary {
    /// 房屋持久化 ID
    pub house_id: u64,
    /// 房屋 Multi 主實體序列號
    pub house_serial: u32,
    /// 屋主網絡序列號
    pub owner_serial: u32,
    /// 屋主角色名稱（離線可解析時提供）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    /// 屋主帳號 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_account_id: Option<String>,
    /// 房屋名稱
    pub name: String,
    /// Multi ID（多磚類型）
    pub multi_id: u16,
    /// 佔地半寬
    pub half_width: i32,
    /// 佔地半長
    pub half_length: i32,
    /// 地圖 ID
    pub map_id: u8,
    /// X 座標
    pub x: i32,
    /// Y 座標
    pub y: i32,
    /// Z 座標
    pub z: i8,
    /// 老化／衰敗狀態
    pub aging_state: HouseAgingState,
    /// Lockdown 物件數
    pub lockdown_count: usize,
    /// Secure 儲物箱數
    pub secure_count: usize,
    /// 房屋附屬組件數（牆體／地板／門窗等）
    pub component_count: usize,
}

impl AdminHouseSummary {
    /// 由持久化紀錄建立摘要；屋主名稱由 `owner_name` 注入。
    #[must_use]
    pub fn from_record(record: &HouseRecord, owner_name: Option<String>) -> Self {
        Self {
            house_id: record.house_id,
            house_serial: record.house_serial,
            owner_serial: record.owner_serial,
            owner_name,
            owner_account_id: record.owner_account_id.clone(),
            name: record.name.clone(),
            multi_id: record.multi_id,
            half_width: record.half_width,
            half_length: record.half_length,
            map_id: record.map_id,
            x: record.x,
            y: record.y,
            z: record.z,
            aging_state: HouseAgingState::Unknown,
            lockdown_count: record.lockdowns.len(),
            secure_count: record.secures.len(),
            component_count: record.components.len(),
        }
    }
}

/// 房屋管理服務錯誤
#[derive(Debug, Error)]
pub enum HouseServiceError {
    /// 找不到指定房屋
    #[error("找不到房屋 {house_id}")]
    NotFound {
        /// 房屋持久化 ID
        house_id: u64,
    },

    /// 持久化層錯誤
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// 管理橋接錯誤
    #[error(transparent)]
    Bridge(#[from] AdminBridgeError),

    /// 背景阻塞任務失敗
    #[error("房屋管理查詢的背景任務失敗：{message}")]
    TaskJoin {
        /// 底層錯誤訊息
        message: String,
    },
}

/// 全服房屋管理服務
#[derive(Clone)]
pub struct HouseService {
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
}

impl HouseService {
    /// 以離線實體儲存與房屋儲存建立服務
    pub fn new(entity_store: Arc<dyn EntityStore>, house_store: Arc<SqliteHouseStore>) -> Self {
        Self {
            entity_store,
            house_store,
        }
    }

    /// 離線實體儲存 Handle
    #[allow(dead_code)] // 供房屋路由與測試重用
    pub fn entity_store(&self) -> &Arc<dyn EntityStore> {
        &self.entity_store
    }

    /// 房屋儲存 Handle
    #[allow(dead_code)] // 供房屋路由與測試重用
    pub fn house_store(&self) -> &Arc<SqliteHouseStore> {
        &self.house_store
    }

    /// 列出全服房屋摘要（未套用篩選）
    pub async fn list_houses(&self) -> Result<Vec<AdminHouseSummary>, HouseServiceError> {
        self.list_houses_filtered(HouseListFilter::default()).await
    }

    /// 依條件列出房屋摘要
    ///
    /// 房屋資料自 [`SqliteHouseStore`] 讀取，屋主名稱則以 [`EntityStore`]
    /// 反序列化 `Player` 組件解析；所有阻塞式操作皆於
    /// [`tokio::task::spawn_blocking`] 內完成。
    pub async fn list_houses_filtered(
        &self,
        filter: HouseListFilter,
    ) -> Result<Vec<AdminHouseSummary>, HouseServiceError> {
        let entity_store = Arc::clone(&self.entity_store);
        let house_store = Arc::clone(&self.house_store);

        tokio::task::spawn_blocking(move || {
            load_houses_blocking(entity_store.as_ref(), house_store.as_ref(), filter)
        })
        .await
        .map_err(|error| HouseServiceError::TaskJoin {
            message: error.to_string(),
        })?
    }

    /// 取得單一房屋摘要
    pub async fn load_house(&self, house_id: u64) -> Result<AdminHouseSummary, HouseServiceError> {
        let entity_store = Arc::clone(&self.entity_store);
        let house_store = Arc::clone(&self.house_store);

        tokio::task::spawn_blocking(move || {
            let record = house_store
                .load_house(house_id)?
                .ok_or(HouseServiceError::NotFound { house_id })?;
            let owner_name = resolve_owner_name(entity_store.as_ref(), record.owner_serial);
            Ok(AdminHouseSummary::from_record(&record, owner_name))
        })
        .await
        .map_err(|error| HouseServiceError::TaskJoin {
            message: error.to_string(),
        })?
    }

    /// 強制拆除指定房屋並回收屋內物件
    ///
    /// 流程：
    /// 1. 先確認 SQLite 房屋紀錄存在，避免對未知房屋派發指令。
    /// 2. 經 [`AdminBridge`] 要求 ECS 回收物件並 despawn 房屋實體群。
    /// 3. 於 `spawn_blocking` 刪除 [`SqliteHouseStore`] 紀錄。
    ///
    /// ECS 若回報房屋不存在，SQLite 紀錄會保留，便于管理員調查資料不一致。
    pub async fn demolish_house(
        &self,
        bridge: &AdminBridge,
        house_id: u64,
        refund_to_bank: bool,
    ) -> Result<DemolishHouseOutcome, HouseServiceError> {
        let house_store = Arc::clone(&self.house_store);
        let exists = tokio::task::spawn_blocking(move || house_store.load_house(house_id))
            .await
            .map_err(|error| HouseServiceError::TaskJoin {
                message: error.to_string(),
            })??;
        if exists.is_none() {
            return Err(HouseServiceError::NotFound { house_id });
        }

        let outcome = bridge.demolish_house(house_id, refund_to_bank).await?;

        let house_store = Arc::clone(&self.house_store);
        let deleted = tokio::task::spawn_blocking(move || house_store.delete_house(house_id))
            .await
            .map_err(|error| HouseServiceError::TaskJoin {
                message: error.to_string(),
            })??;
        if !deleted {
            warn!(house_id, "ECS 拆除完成但 SQLite 房屋紀錄已不存在");
        }

        Ok(outcome)
    }
}

impl std::fmt::Debug for HouseService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HouseService")
            .field("entity_store", &self.entity_store)
            .field("house_store", &self.house_store)
            .finish()
    }
}

fn load_houses_blocking(
    entity_store: &dyn EntityStore,
    house_store: &SqliteHouseStore,
    filter: HouseListFilter,
) -> Result<Vec<AdminHouseSummary>, HouseServiceError> {
    let records = house_store.load_houses()?;
    let owner_serials: HashSet<u32> = records.iter().map(|record| record.owner_serial).collect();
    let owner_names = resolve_owner_names(entity_store, &owner_serials);

    let mut houses: Vec<AdminHouseSummary> = records
        .iter()
        .map(|record| {
            let owner_name = owner_names.get(&record.owner_serial).cloned();
            AdminHouseSummary::from_record(record, owner_name)
        })
        .filter(|house| filter.matches(house))
        .collect();
    houses.sort_by_key(|house| house.house_id);
    Ok(houses)
}

fn resolve_owner_names(
    entity_store: &dyn EntityStore,
    owner_serials: &HashSet<u32>,
) -> std::collections::HashMap<u32, String> {
    let mut names = std::collections::HashMap::new();
    if owner_serials.is_empty() {
        return names;
    }
    let entity_ids = match entity_store.get_all_entity_ids() {
        Ok(ids) => ids,
        Err(error) => {
            warn!(%error, "列舉離線實體失敗，屋主名稱將留空");
            return names;
        }
    };

    for entity_id in entity_ids {
        let serial = owner_serial_for_character_id(entity_id);
        if !owner_serials.contains(&serial) || names.contains_key(&serial) {
            continue;
        }
        let Ok(data) = entity_store.load_entity_data(entity_id) else {
            continue;
        };
        if let Some(name) = player_name(&data.components)
            && !name.trim().is_empty()
        {
            names.insert(serial, name);
        }
    }
    names
}

fn resolve_owner_name(entity_store: &dyn EntityStore, owner_serial: u32) -> Option<String> {
    let direct = u64::from(owner_serial);
    if let Ok(data) = entity_store.load_entity_data(direct)
        && let Some(name) = player_name(&data.components)
        && !name.trim().is_empty()
    {
        return Some(name);
    }

    let mut serials = HashSet::new();
    serials.insert(owner_serial);
    resolve_owner_names(entity_store, &serials).remove(&owner_serial)
}

fn player_name(components: &std::collections::HashMap<String, Vec<u8>>) -> Option<String> {
    let bytes = components.get("Player")?;
    if let Ok(player) = bincode::deserialize::<PlayerPersistData>(bytes) {
        return Some(player.character_name);
    }
    if let Ok(player) = bincode::deserialize::<PlayerPersistDataV1>(bytes) {
        return Some(player.character_name);
    }
    None
}

#[derive(Debug, Deserialize)]
struct PlayerPersistData {
    account_name: String,
    character_name: String,
    player_id: u32,
    hit_points: u16,
    max_hit_points: u16,
    mana: u16,
    max_mana: u16,
    stamina: u16,
    max_stamina: u16,
    strength: u16,
    dexterity: u16,
    intelligence: u16,
    skills: Vec<(u16, u16)>,
    backpack_capacity: u16,
    current_weight: u16,
    in_combat: bool,
    tithing_points: u32,
    karma: i32,
    fame: i32,
    followers: u8,
    followers_max: u8,
    murder_counts: u32,
    criminal: bool,
}

#[derive(Debug, Deserialize)]
struct PlayerPersistDataV1 {
    account_name: String,
    character_name: String,
    player_id: u32,
    hit_points: u16,
    max_hit_points: u16,
    mana: u16,
    max_mana: u16,
    stamina: u16,
    max_stamina: u16,
    strength: u16,
    dexterity: u16,
    intelligence: u16,
    skills: Vec<(u16, u16)>,
    backpack_capacity: u16,
    current_weight: u16,
    in_combat: bool,
    tithing_points: u32,
    karma: i32,
    fame: i32,
}
