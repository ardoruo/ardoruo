//! 角色全維度財產聚合查詢服務（`T3.2.1`）
//!
//! 本服務在 Web 管理層彙整單一角色的完整財產視圖：
//! 1. 基礎屬性、技能、座標與在線狀態。
//! 2. 背包與銀行物件及金幣總額。
//! 3. 名下房屋（座標、多磚類型、老化狀態、Lockdown 與 Secure 數量）。
//!
//! 架構邊界：
//! - 線上角色資料由呼叫端（HTTP 路由經 [`AdminBridge`](super::bridge::AdminBridge)）
//!   轉換為 [`OnlineCharacterSnapshot`] 後注入，本服務**不持有、也不鎖定** Bevy ECS
//!   `World`。
//! - 離線角色資料一律讀取 [`EntityStore`]（正式環境為
//!   [`SqliteEntityStore`](crate::persistence::SqliteEntityStore)）。
//! - 所有阻塞式 SQLite 操作與組件反序列化皆在
//!   [`tokio::task::spawn_blocking`] 內執行，不阻塞非同步執行器。
//!
//! `[待確認規格]`：房屋老化／衰敗狀態目前尚未持久化於 `houses` 資料表，因此
//! 一律回報 [`HouseAgingState::Unknown`]，待後續房屋老化任務補齊。

use std::collections::HashMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::core::ecs::components::{
    PersistedBackpackItem, PersistedEquippedItem, PersistedPlayerItems,
    decode_persisted_player_items,
};
use crate::core::ecs::systems::skill::SkillId;
use crate::core::item_network::{ITEM_ID_BANK_CHECK, ITEM_ID_GOLD};
use crate::persistence::{EntityStore, HouseRecord, PersistenceError, SqliteHouseStore};

/// 角色技能鎖定狀態（與 ECS `SkillLockState` 對齊的可序列化表示）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CharacterSkillLock {
    /// 上升
    Up,
    /// 下降
    Down,
    /// 鎖定
    Locked,
}

/// 角色基礎屬性
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CharacterStats {
    /// 力量
    pub strength: u16,
    /// 敏捷
    pub dexterity: u16,
    /// 智力
    pub intelligence: u16,
    /// 目前生命值
    pub hit_points: u16,
    /// 生命值上限
    pub max_hit_points: u16,
    /// 目前法力值
    pub mana: u16,
    /// 法力值上限
    pub max_mana: u16,
    /// 目前耐力值
    pub stamina: u16,
    /// 耐力值上限
    pub max_stamina: u16,
}

/// 單一技能摘要
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterSkill {
    /// 技能索引（ClassicUO 標準 0..=57，自訂技能可為其他值）
    pub id: u16,
    /// 技能名稱
    pub name: String,
    /// 目前技能值
    pub value: f32,
    /// 技能上限
    pub cap: f32,
    /// 鎖定狀態
    pub lock_state: CharacterSkillLock,
}

/// 角色座標
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CharacterLocation {
    /// 地圖 ID
    pub map_id: u8,
    /// X 座標
    pub x: i32,
    /// Y 座標
    pub y: i32,
    /// Z 座標
    pub z: i8,
}

/// 背包／銀行單一物件摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterItemSummary {
    /// 物件網絡序列號（離線快照未保存時為 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<u32>,
    /// 圖形 ID
    pub item_id: u16,
    /// 物件名稱
    pub name: String,
    /// 堆疊數量
    pub amount: u16,
    /// 顏色 Hue
    pub hue: u16,
    /// 物件價值
    pub value: u32,
    /// 單件重量
    pub weight: u16,
    /// 容器內 X 位置（無容器座標時為 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_x: Option<u16>,
    /// 容器內 Y 位置（無容器座標時為 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_y: Option<u16>,
}

/// 房屋老化／衰敗狀態
///
/// `[待確認規格]`：現行 `houses` 資料表尚未保存老化資訊，聚合查詢固定回報
/// [`Self::Unknown`]；保留列舉以便後續房屋老化任務直接接線。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HouseAgingState {
    /// 尚未取得老化資料
    #[default]
    Unknown,
    /// 正常維護中
    Active,
    /// 閒置待衰退
    Idle,
    /// 已列入拆除
    Condemned,
}

/// 角色名下房屋摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterHouseSummary {
    /// 房屋持久化 ID
    pub house_id: u64,
    /// 房屋 Multi 主實體序列號
    pub house_serial: u32,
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
    /// Secure 儲物箱物件數
    pub secure_count: usize,
}

impl From<&HouseRecord> for CharacterHouseSummary {
    fn from(house: &HouseRecord) -> Self {
        Self {
            house_id: house.house_id,
            house_serial: house.house_serial,
            name: house.name.clone(),
            multi_id: house.multi_id,
            half_width: house.half_width,
            half_length: house.half_length,
            map_id: house.map_id,
            x: house.x,
            y: house.y,
            z: house.z,
            aging_state: HouseAgingState::Unknown,
            lockdown_count: house.lockdowns.len(),
            secure_count: house.secures.len(),
        }
    }
}

/// 線上角色快照
///
/// 由 HTTP 路由經 [`AdminBridge`](super::bridge::AdminBridge) 取得 ECS 線上資料後
/// 轉換而成；服務層只消費此純資料結構，不接觸 `World`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnlineCharacterSnapshot {
    /// 角色持久化實體 ID
    pub character_id: u64,
    /// 角色網絡序列號（房屋 `owner_serial` 使用）
    pub owner_serial: u32,
    /// 角色名稱
    pub name: String,
    /// 所屬帳號名稱
    pub account_name: String,
    /// 基礎屬性
    pub stats: CharacterStats,
    /// 技能清單
    pub skills: Vec<CharacterSkill>,
    /// 所在座標
    pub location: CharacterLocation,
    /// 背包金幣總額
    pub backpack_gold: u32,
    /// 銀行金幣總額
    pub bank_gold: u32,
    /// 裝備欄物件
    pub equipped_items: Vec<CharacterItemSummary>,
    /// 背包物件
    pub backpack_items: Vec<CharacterItemSummary>,
    /// 銀行物件
    pub bank_items: Vec<CharacterItemSummary>,
}

/// 角色全維度財產聚合結果
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterDetail {
    /// 角色持久化實體 ID
    pub character_id: u64,
    /// 角色網絡序列號（房屋擁有者比對鍵）
    pub owner_serial: u32,
    /// 是否為線上角色
    pub online: bool,
    /// 角色名稱
    pub name: String,
    /// 所屬帳號名稱
    pub account_name: String,
    /// 基礎屬性
    pub stats: CharacterStats,
    /// 技能清單
    pub skills: Vec<CharacterSkill>,
    /// 座標
    pub location: CharacterLocation,
    /// 背包金幣總額
    pub backpack_gold: u32,
    /// 銀行金幣總額
    pub bank_gold: u32,
    /// 背包與銀行金幣合計
    pub total_gold: u32,
    /// 裝備欄物件
    pub equipped_items: Vec<CharacterItemSummary>,
    /// 背包物件
    pub backpack_items: Vec<CharacterItemSummary>,
    /// 銀行物件
    pub bank_items: Vec<CharacterItemSummary>,
    /// 名下房屋
    pub houses: Vec<CharacterHouseSummary>,
}

/// 角色聚合查詢錯誤
#[derive(Debug, Error)]
pub enum CharacterServiceError {
    /// 找不到指定角色
    #[error("找不到角色 {character_id}")]
    NotFound {
        /// 角色持久化實體 ID
        character_id: u64,
    },

    /// 持久化層錯誤
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// 背景阻塞任務失敗
    #[error("角色聚合查詢的背景任務失敗：{message}")]
    TaskJoin {
        /// 底層錯誤訊息
        message: String,
    },
}

/// 角色全維度財產聚合服務
#[derive(Clone)]
pub struct CharacterService {
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
}

impl CharacterService {
    /// 以離線實體儲存與房屋儲存建立服務
    pub fn new(entity_store: Arc<dyn EntityStore>, house_store: Arc<SqliteHouseStore>) -> Self {
        Self {
            entity_store,
            house_store,
        }
    }

    /// 離線實體儲存 Handle
    #[allow(dead_code)] // 供後續角色路由與測試重用
    pub fn entity_store(&self) -> &Arc<dyn EntityStore> {
        &self.entity_store
    }

    /// 房屋儲存 Handle
    #[allow(dead_code)] // 供後續角色路由與測試重用
    pub fn house_store(&self) -> &Arc<SqliteHouseStore> {
        &self.house_store
    }

    /// 查詢單一角色的全維度財產聚合資料
    ///
    /// `online` 為 `Some` 時優先採用 ECS 線上快照；為 `None` 時改讀取離線
    /// [`EntityStore`]。房屋資料一律自 [`SqliteHouseStore`] 讀取。所有阻塞式
    /// 存取皆包裝於 [`tokio::task::spawn_blocking`]，不阻塞非同步執行器。
    pub async fn load_character_detail(
        &self,
        character_id: u64,
        online: Option<OnlineCharacterSnapshot>,
    ) -> Result<CharacterDetail, CharacterServiceError> {
        let entity_store = Arc::clone(&self.entity_store);
        let house_store = Arc::clone(&self.house_store);

        tokio::task::spawn_blocking(move || {
            load_character_detail_blocking(entity_store, house_store, character_id, online)
        })
        .await
        .map_err(|error| CharacterServiceError::TaskJoin {
            message: error.to_string(),
        })?
    }

    /// 聚合所有離線角色背包與銀行的金幣總額（排除目前線上角色）
    ///
    /// `exclude_serials` 為線上角色序列號；這些角色的持久化列仍存在於 SQLite，
    /// 需排除以避免與 ECS 線上快照重複計算。掃描於
    /// [`tokio::task::spawn_blocking`] 執行，不阻塞非同步執行器。
    pub async fn collect_offline_gold(
        &self,
        exclude_serials: &[u32],
    ) -> Result<OfflineGoldTotals, CharacterServiceError> {
        let entity_store = Arc::clone(&self.entity_store);
        let exclude = exclude_serials.to_vec();
        tokio::task::spawn_blocking(move || {
            collect_offline_gold_blocking(entity_store.as_ref(), &exclude)
        })
        .await
        .map_err(|error| CharacterServiceError::TaskJoin {
            message: error.to_string(),
        })?
    }
}

impl std::fmt::Debug for CharacterService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CharacterService")
            .field("entity_store", &self.entity_store)
            .field("house_store", &self.house_store)
            .finish()
    }
}

/// 離線角色金幣聚合結果
///
/// 僅涵蓋 SQLite 可還原範圍（背包＋銀行，並以 `Inventory.gold` 補齊未實體化獎勵金幣）；
/// 離線房屋容器因 `ItemLocation`／`Container` 未持久化而無法還原。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineGoldTotals {
    /// 離線角色背包金幣合計（含 `Inventory.gold` 補齊）
    pub backpack_gold: u64,
    /// 離線角色銀行金幣合計
    pub bank_gold: u64,
    /// 背包與銀行金幣合計
    pub gold: u64,
    /// 離線角色背包支票面額合計
    pub backpack_cheque: u64,
    /// 離線角色銀行支票面額合計
    pub bank_cheque: u64,
    /// 背包與銀行支票面額合計
    pub cheque: u64,
    /// 實際納入的角色數
    pub character_count: usize,
}

fn collect_offline_gold_blocking(
    entity_store: &dyn EntityStore,
    exclude_serials: &[u32],
) -> Result<OfflineGoldTotals, CharacterServiceError> {
    let mut totals = OfflineGoldTotals::default();
    for character_id in entity_store.get_all_entity_ids()? {
        let data = match entity_store.load_entity_data(character_id) {
            Ok(data) => data,
            Err(error) if error.is_not_found() => continue,
            Err(error) => return Err(CharacterServiceError::Persistence(error)),
        };
        let player_serial = character_serial_from_components(&data.components);
        let fallback_serial = owner_serial_for_character_id(character_id);
        if exclude_serials
            .iter()
            .any(|serial| Some(*serial) == player_serial || *serial == fallback_serial)
        {
            continue;
        }
        let Some(totals_for_character) = offline_backpack_and_bank_gold(&data.components) else {
            continue;
        };
        totals.backpack_gold = totals
            .backpack_gold
            .saturating_add(totals_for_character.backpack_gold);
        totals.bank_gold = totals
            .bank_gold
            .saturating_add(totals_for_character.bank_gold);
        totals.gold = totals.gold.saturating_add(
            totals_for_character
                .backpack_gold
                .saturating_add(totals_for_character.bank_gold),
        );
        totals.backpack_cheque = totals
            .backpack_cheque
            .saturating_add(totals_for_character.backpack_cheque);
        totals.bank_cheque = totals
            .bank_cheque
            .saturating_add(totals_for_character.bank_cheque);
        totals.cheque = totals.cheque.saturating_add(
            totals_for_character
                .backpack_cheque
                .saturating_add(totals_for_character.bank_cheque),
        );
        totals.character_count += 1;
    }
    Ok(totals)
}

/// 單一離線角色的背包／銀行金幣與支票面額合計
///
/// 支票以 `Bank Check` 物品面額 (`worth`) 計價，不將張數計入金幣。
fn offline_backpack_and_bank_gold(
    components: &HashMap<String, Vec<u8>>,
) -> Option<OfflineGoldTotals> {
    let persisted = decode_persisted_items_component(components);
    let backpack = persisted
        .as_ref()
        .map(|items| sum_persisted_gold(&items.backpack))
        .unwrap_or(0);
    let bank = persisted
        .as_ref()
        .map(|items| sum_persisted_gold(&items.bank_box))
        .unwrap_or(0);
    let backpack_cheque = persisted
        .as_ref()
        .map(|items| sum_persisted_cheque(&items.backpack))
        .unwrap_or(0);
    let bank_cheque = persisted
        .as_ref()
        .map(|items| sum_persisted_cheque(&items.bank_box))
        .unwrap_or(0);
    let inventory_gold = decode_component::<(Vec<u64>, u16, u16, u16, u32)>(components, "Inventory")
        .map(|(_items, _max_slots, _max_weight, _current_weight, gold)| gold);
    if persisted.is_none() && inventory_gold.is_none() {
        return None;
    }
    let backpack_gold = backpack.max(inventory_gold.unwrap_or(0));
    Some(OfflineGoldTotals {
        backpack_gold: u64::from(backpack_gold),
        bank_gold: u64::from(bank),
        gold: 0,
        backpack_cheque,
        bank_cheque,
        cheque: 0,
        character_count: 0,
    })
}

/// 離線背包／銀行物品清單的金幣合計
fn sum_persisted_gold(items: &[PersistedBackpackItem]) -> u32 {
    items
        .iter()
        .filter(|item| item.item.item_id == ITEM_ID_GOLD)
        .fold(0u32, |total, item| {
            total.saturating_add(u32::from(item.item.amount))
        })
}

/// 離線背包／銀行物品清單的支票面額合計（僅計面額，不計張數）
fn sum_persisted_cheque(items: &[PersistedBackpackItem]) -> u64 {
    items
        .iter()
        .filter(|item| item.item.item_id == ITEM_ID_BANK_CHECK)
        .fold(0u64, |total, item| total.saturating_add(item.item.worth))
}

/// 依角色持久化實體 ID 推導房屋擁有者網路序列號
///
/// 新創角色之 `entity_id` 本身即為合法 Mobile 序列號；若為超界舊資料，
/// 則以高低位折疊至 31 位元範圍，結果保證不為 0。
pub fn owner_serial_for_character_id(character_id: u64) -> u32 {
    match u32::try_from(character_id) {
        Ok(serial) if serial != 0 => serial,
        _ => {
            let folded = ((character_id ^ (character_id >> 32)) as u32) & 0x7FFF_FFFF;
            if folded == 0 { 1 } else { folded }
        }
    }
}

/// 由離線組件解析角色網絡序列號（`Player.player_id`）
///
/// 少數舊存檔的房屋、船隻、獸欄與任務資料以序列號而非持久化實體 ID 為鍵，
/// 清空角色時需同時涵蓋兩者，避免留下孤兒資料。
pub fn character_serial_from_components(components: &HashMap<String, Vec<u8>>) -> Option<u32> {
    let bytes = components.get("Player")?;
    if let Ok(player) = bincode::deserialize::<PlayerPersistData>(bytes) {
        return Some(player.player_id);
    }
    if let Ok(player) = bincode::deserialize::<PlayerPersistDataV1>(bytes) {
        return Some(player.player_id);
    }
    None
}

/// 統計離線快照中背包、銀行與裝備物品的總件數
pub fn persisted_item_count_from_components(components: &HashMap<String, Vec<u8>>) -> usize {
    decode_persisted_items_component(components).map_or(0, |items| {
        items.equipped.len() + items.backpack.len() + items.bank_box.len()
    })
}

fn load_character_detail_blocking(
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
    character_id: u64,
    online: Option<OnlineCharacterSnapshot>,
) -> Result<CharacterDetail, CharacterServiceError> {
    let online_flag = online.is_some();
    let owner_serial = online
        .as_ref()
        .map(|snapshot| snapshot.owner_serial)
        .unwrap_or_else(|| owner_serial_for_character_id(character_id));

    let houses = house_store.load_houses_by_owner(owner_serial)?;
    let houses = houses.iter().map(CharacterHouseSummary::from).collect();

    let base = match online {
        Some(snapshot) => CharacterBase::from_online(snapshot),
        None => load_offline_character(entity_store.as_ref(), character_id)?,
    };

    Ok(CharacterDetail {
        character_id,
        owner_serial,
        online: online_flag,
        name: base.name,
        account_name: base.account_name,
        stats: base.stats,
        skills: base.skills,
        location: base.location,
        backpack_gold: base.backpack_gold,
        bank_gold: base.bank_gold,
        total_gold: base.backpack_gold.saturating_add(base.bank_gold),
        equipped_items: base.equipped_items,
        backpack_items: base.backpack_items,
        bank_items: base.bank_items,
        houses,
    })
}

/// 角色基礎資料（線上／離線共用中介結構）
struct CharacterBase {
    name: String,
    account_name: String,
    stats: CharacterStats,
    skills: Vec<CharacterSkill>,
    location: CharacterLocation,
    backpack_gold: u32,
    bank_gold: u32,
    equipped_items: Vec<CharacterItemSummary>,
    backpack_items: Vec<CharacterItemSummary>,
    bank_items: Vec<CharacterItemSummary>,
}

impl CharacterBase {
    fn from_online(snapshot: OnlineCharacterSnapshot) -> Self {
        Self {
            name: snapshot.name,
            account_name: snapshot.account_name,
            stats: snapshot.stats,
            skills: snapshot.skills,
            location: snapshot.location,
            backpack_gold: snapshot.backpack_gold,
            bank_gold: snapshot.bank_gold,
            equipped_items: snapshot.equipped_items,
            backpack_items: snapshot.backpack_items,
            bank_items: snapshot.bank_items,
        }
    }
}

fn load_offline_character(
    entity_store: &dyn EntityStore,
    character_id: u64,
) -> Result<CharacterBase, CharacterServiceError> {
    let entity_data = match entity_store.load_entity_data(character_id) {
        Ok(data) => data,
        Err(error) if error.is_not_found() => {
            return Err(CharacterServiceError::NotFound { character_id });
        }
        Err(error) => return Err(CharacterServiceError::Persistence(error)),
    };

    let components = entity_data.components;
    let player = decode_player(&components);
    let location = decode_component::<(f32, f32, f32, f32, f32, f32, f32, f32, u8, u8)>(
        &components,
        "Transform",
    )
    .map(
        |(x, y, z, _rx, _ry, _rz, _rw, _scale, map_id, _facing)| CharacterLocation {
            map_id,
            x: x.round() as i32,
            y: y.round() as i32,
            z: z.round() as i8,
        },
    )
    .unwrap_or_default();

    let stats = decode_component::<(u16, u16, u16, u16, u16, u16, u16, u16, u16)>(
        &components,
        "CombatStats",
    )
    .map(
        |(
            strength,
            dexterity,
            intelligence,
            hit_points,
            max_hit_points,
            mana,
            max_mana,
            stamina,
            max_stamina,
        )| CharacterStats {
            strength,
            dexterity,
            intelligence,
            hit_points,
            max_hit_points,
            mana,
            max_mana,
            stamina,
            max_stamina,
        },
    )
    .or_else(|| player.as_ref().map(|player| player.stats))
    .unwrap_or_default();

    let skills =
        decode_component::<(Vec<(u16, String, f32, f32, u8)>, f32, f32)>(&components, "SkillSet")
            .map(|(skills, _total_cap, _max_total_cap)| {
                skills
                    .into_iter()
                    .map(|(id, name, value, cap, lock_state)| CharacterSkill {
                        id,
                        name,
                        value,
                        cap,
                        lock_state: decode_lock_state(lock_state),
                    })
                    .collect()
            })
            .or_else(|| {
                player.as_ref().map(|player| {
                    player
                        .skills
                        .iter()
                        .map(|&(id, value)| CharacterSkill {
                            id,
                            name: SkillId::from(id).name().to_string(),
                            value: f32::from(value),
                            cap: 100.0,
                            lock_state: CharacterSkillLock::Up,
                        })
                        .collect()
                })
            })
            .unwrap_or_default();

    let persisted = decode_persisted_items_component(&components);
    let (equipped_items, backpack_items, bank_items) = match persisted {
        Some(persisted) => (
            persisted
                .equipped
                .iter()
                .map(summary_from_persisted_equipped)
                .collect::<Vec<_>>(),
            persisted
                .backpack
                .iter()
                .map(summary_from_persisted)
                .collect::<Vec<_>>(),
            persisted
                .bank_box
                .iter()
                .map(summary_from_persisted)
                .collect::<Vec<_>>(),
        ),
        None => (Vec::new(), Vec::new(), Vec::new()),
    };

    // `Inventory.gold` 可能記錄未實體化為金幣堆疊的獎勵金幣，與背包內金幣
    // 堆疊取最大值，避免重複計價同時涵蓋兩種來源。
    let inventory_gold =
        decode_component::<(Vec<u64>, u16, u16, u16, u32)>(&components, "Inventory")
            .map(|(_items, _max_slots, _max_weight, _current_weight, gold)| gold)
            .unwrap_or(0);
    let backpack_gold = sum_gold(&backpack_items).max(inventory_gold);
    let bank_gold = sum_gold(&bank_items);

    Ok(CharacterBase {
        name: player
            .as_ref()
            .map(|player| player.character_name.clone())
            .unwrap_or_default(),
        account_name: player
            .as_ref()
            .map(|player| player.account_name.clone())
            .unwrap_or_default(),
        stats,
        skills,
        location,
        backpack_gold,
        bank_gold,
        equipped_items,
        backpack_items,
        bank_items,
    })
}

fn decode_lock_state(lock_state: u8) -> CharacterSkillLock {
    match lock_state {
        1 => CharacterSkillLock::Down,
        2 => CharacterSkillLock::Locked,
        _ => CharacterSkillLock::Up,
    }
}

fn summary_from_persisted(
    item: &crate::core::ecs::components::PersistedBackpackItem,
) -> CharacterItemSummary {
    CharacterItemSummary {
        serial: item.serial.filter(|serial| *serial != 0),
        item_id: item.item.item_id,
        name: item.item.name.clone(),
        amount: item.item.amount,
        hue: item.item.color,
        value: item.item.value,
        weight: item.item.weight,
        container_x: item.container_x,
        container_y: item.container_y,
    }
}

fn summary_from_persisted_equipped(item: &PersistedEquippedItem) -> CharacterItemSummary {
    CharacterItemSummary {
        serial: item.serial.filter(|serial| *serial != 0),
        item_id: item.item.item_id,
        name: item.item.name.clone(),
        amount: item.item.amount,
        hue: item.item.color,
        value: item.item.value,
        weight: item.item.weight,
        container_x: None,
        container_y: None,
    }
}

fn sum_gold(items: &[CharacterItemSummary]) -> u32 {
    items
        .iter()
        .filter(|item| item.item_id == ITEM_ID_GOLD)
        .fold(0u32, |total, item| {
            total.saturating_add(u32::from(item.amount))
        })
}

/// 解碼離線玩家物品快照，並相容未保存物品序列號的舊版格式。
fn decode_persisted_items_component(
    components: &HashMap<String, Vec<u8>>,
) -> Option<PersistedPlayerItems> {
    let bytes = components.get("PersistedPlayerItems")?;
    match decode_persisted_player_items(bytes) {
        Ok(value) => Some(value),
        Err(error) => {
            warn!(
                error = %error,
                "角色離線物品快照反序列化失敗，已略過該組件"
            );
            None
        }
    }
}

/// 嘗試從離線組件位元組解碼指定型別；缺失或格式不符時回傳 `None` 並記錄警告，
/// 避免單一損壞組件使整筆聚合查詢失敗。
fn decode_component<T: DeserializeOwned>(
    components: &HashMap<String, Vec<u8>>,
    component_name: &str,
) -> Option<T> {
    let bytes = components.get(component_name)?;
    match bincode::deserialize::<T>(bytes) {
        Ok(value) => Some(value),
        Err(error) => {
            warn!(
                component = component_name,
                error = %error,
                "角色離線組件反序列化失敗，已略過該組件"
            );
            None
        }
    }
}

/// 離線 `Player` 組件解碼結果
struct OfflinePlayer {
    account_name: String,
    character_name: String,
    stats: CharacterStats,
    skills: Vec<(u16, u16)>,
}

/// `Player` 組件第 3 版持久化格式（欄位順序須與
/// `persistence::entity_repository::PlayerPersistDataV3` 完全一致）。
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct PlayerPersistDataV3 {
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
    stat_cap: u16,
    stat_max: u16,
    strength_lock: u8,
    dexterity_lock: u8,
    intelligence_lock: u8,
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

impl PlayerPersistDataV3 {
    fn into_offline(self) -> OfflinePlayer {
        OfflinePlayer {
            account_name: self.account_name,
            character_name: self.character_name,
            stats: CharacterStats {
                strength: self.strength,
                dexterity: self.dexterity,
                intelligence: self.intelligence,
                hit_points: self.hit_points,
                max_hit_points: self.max_hit_points,
                mana: self.mana,
                max_mana: self.max_mana,
                stamina: self.stamina,
                max_stamina: self.max_stamina,
            },
            skills: self.skills,
        }
    }
}

fn decode_player(components: &HashMap<String, Vec<u8>>) -> Option<OfflinePlayer> {
    let bytes = components.get("Player")?;
    // 寫入端（`persistence::entity_repository::PlayerSerializer`）自 V3 起改寫
    // `PlayerPersistDataV3`（新增 `stat_cap` / `stat_max` / 三個 `u8` lock 欄位）。
    // bincode 是位置式編碼且預設不允許尾端剩餘位元組，舊的 V2/V1 讀取器對新資料
    // 一律解碼失敗 → 角色名、屬性全被略過（實測 94 bytes 的 V3 資料在 V2 讀取器
    // 下讀成 "unexpected end of file"）。因此必須先試 V3。
    if let Ok(player) = bincode::deserialize::<PlayerPersistDataV3>(bytes) {
        return Some(player.into_offline());
    }
    if let Ok(player) = bincode::deserialize::<PlayerPersistData>(bytes) {
        return Some(player.into_offline());
    }
    if let Ok(player) = bincode::deserialize::<PlayerPersistDataV1>(bytes) {
        return Some(player.into_offline());
    }
    warn!("角色離線 Player 組件格式無法辨識，已略過");
    None
}

/// `Player` 組件第 2 版持久化格式（欄位順序須與寫入端一致）
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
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

impl PlayerPersistData {
    fn into_offline(self) -> OfflinePlayer {
        OfflinePlayer {
            account_name: self.account_name,
            character_name: self.character_name,
            stats: CharacterStats {
                strength: self.strength,
                dexterity: self.dexterity,
                intelligence: self.intelligence,
                hit_points: self.hit_points,
                max_hit_points: self.max_hit_points,
                mana: self.mana,
                max_mana: self.max_mana,
                stamina: self.stamina,
                max_stamina: self.max_stamina,
            },
            skills: self.skills,
        }
    }
}

/// `Player` 組件第 1 版持久化格式（向後相容）
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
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

impl PlayerPersistDataV1 {
    fn into_offline(self) -> OfflinePlayer {
        OfflinePlayer {
            account_name: self.account_name,
            character_name: self.character_name,
            stats: CharacterStats {
                strength: self.strength,
                dexterity: self.dexterity,
                intelligence: self.intelligence,
                hit_points: self.hit_points,
                max_hit_points: self.max_hit_points,
                mana: self.mana,
                max_mana: self.max_mana,
                stamina: self.stamina,
                max_stamina: self.max_stamina,
            },
            skills: self.skills,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use bevy_ecs::prelude::*;
    use glam::Vec3;

    use crate::core::ecs::components::{
        Item, PersistedBackpackItem, PersistedEquippedItem, PersistedPlayerItems, Player, Transform,
    };
    use crate::core::ecs::systems::skill::{Skill, SkillLockState, SkillSet};
    use crate::persistence::{
        HouseComponentKind, HouseComponentRecord, HouseLockdownRecord, HouseRecord,
        HouseSecureRecord, SqliteEntityStore,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn gold(amount: u16) -> Item {
        let mut item = Item::new(ITEM_ID_GOLD, "Gold");
        item.amount = amount;
        item
    }

    fn backpack_item(item: Item, x: u16, y: u16, serial: Option<u32>) -> PersistedBackpackItem {
        PersistedBackpackItem {
            item,
            container_x: Some(x),
            container_y: Some(y),
            serial,
            spellbook: None,
        }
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
            owner_account_id: Some("acct".to_string()),
            name: format!("House {house_id}"),
            components: vec![HouseComponentRecord::simple(
                0x4000_1000 + house_id as u32,
                HouseComponentKind::Floor,
                0x0006,
                (0, 0, 0),
                false,
                "House Floor",
            )],
            access_list: Vec::new(),
            lockdowns: vec![HouseLockdownRecord {
                serial: 0x4000_2000 + house_id as u32,
                locked_by: owner_serial,
            }],
            secures: vec![HouseSecureRecord {
                serial: 0x4000_3000 + house_id as u32,
                owner_serial,
            }],
        }
    }

    fn seed_offline_character(
        store: &SqliteEntityStore,
    ) -> Result<(u64, OnlineCharacterSnapshot), Box<dyn std::error::Error>> {
        let mut world = World::new();

        let mut player = Player::new("acct_hero", "Hero", 7);
        player.strength = 80;
        player.dexterity = 70;
        player.intelligence = 60;
        player.hit_points = 90;
        player.max_hit_points = 100;
        player.mana = 40;
        player.max_mana = 50;
        player.stamina = 30;
        player.max_stamina = 40;
        player.skills = vec![(25, 500)];

        let mut skills = SkillSet::default();
        skills.skills.insert(
            SkillId::Magery,
            Skill {
                id: SkillId::Magery,
                name: "Magery".to_string(),
                value: 55.5,
                cap: 100.0,
                lock_state: SkillLockState::Locked,
            },
        );

        let persisted = PersistedPlayerItems {
            equipped: vec![PersistedEquippedItem {
                layer: 0x05,
                item: Item::new(0x1517, "Shirt"),
                serial: Some(0x4000_1000),
                spellbook: None,
            }],
            backpack: vec![
                backpack_item(gold(500), 10, 20, Some(0x4000_1001)),
                backpack_item(Item::new(0x0F5E, "Sword"), 11, 21, Some(0x4000_1002)),
            ],
            bank_box: vec![
                backpack_item(gold(250), 30, 40, Some(0x4000_1003)),
                backpack_item(Item::new(0x0E21, "Bank Chest"), 31, 41, Some(0x4000_1004)),
            ],
        };

        let entity = world
            .spawn((
                Transform::new(Vec3::new(1438.0, 1695.0, 5.0), 0, 0),
                player,
                skills,
                persisted,
            ))
            .id();
        let character_id = entity.to_bits();
        store.save_entity(entity, &world)?;

        let snapshot = OnlineCharacterSnapshot {
            character_id,
            owner_serial: owner_serial_for_character_id(character_id),
            name: "Hero".to_string(),
            account_name: "acct_hero".to_string(),
            stats: CharacterStats::default(),
            skills: Vec::new(),
            location: CharacterLocation::default(),
            backpack_gold: 0,
            bank_gold: 0,
            equipped_items: Vec::new(),
            backpack_items: Vec::new(),
            bank_items: Vec::new(),
        };
        Ok((character_id, snapshot))
    }

    #[tokio::test]
    async fn offline_cheque_aggregation_counts_worth_not_stacks() -> TestResult {
        use crate::core::item_network::ITEM_ID_BANK_CHECK;

        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

        let mut world = World::new();
        let mut check_25k = Item::new(ITEM_ID_BANK_CHECK, "Bank Check");
        check_25k.worth = 25_000;
        let mut check_90k = Item::new(ITEM_ID_BANK_CHECK, "Bank Check");
        check_90k.worth = 90_000;
        let mut bank_check = Item::new(ITEM_ID_BANK_CHECK, "Bank Check");
        bank_check.worth = 1_000_000;
        let persisted = PersistedPlayerItems {
            equipped: Vec::new(),
            backpack: vec![
                backpack_item(check_25k, 10, 10, Some(0x4000_2001)),
                backpack_item(check_90k, 11, 10, Some(0x4000_2002)),
            ],
            bank_box: vec![backpack_item(bank_check, 30, 40, Some(0x4000_2003))],
        };
        let entity = world
            .spawn((
                Transform::new(Vec3::new(1438.0, 1695.0, 5.0), 0, 0),
                Player::new("acct_check", "CheckHero", 9),
                persisted,
            ))
            .id();
        entity_store.save_entity(entity, &world)?;

        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );
        let totals = service.collect_offline_gold(&[]).await?;

        assert_eq!(totals.backpack_cheque, 115_000);
        assert_eq!(totals.bank_cheque, 1_000_000);
        assert_eq!(totals.cheque, 1_115_000);
        assert_eq!(totals.gold, 0, "支票面額不得計入金幣小計");
        assert_eq!(totals.character_count, 1);
        Ok(())
    }

    #[tokio::test]
    async fn offline_character_aggregates_stats_items_and_houses() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

        let (character_id, _online) = seed_offline_character(&entity_store)?;
        let owner_serial = owner_serial_for_character_id(character_id);

        house_store.save_house(&sample_house(1, owner_serial))?;
        house_store.save_house(&sample_house(2, owner_serial))?;
        // 他人房屋不得出現在查詢結果
        house_store.save_house(&sample_house(3, owner_serial.wrapping_add(99)))?;

        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );
        let detail = service.load_character_detail(character_id, None).await?;

        assert!(!detail.online);
        assert_eq!(detail.character_id, character_id);
        assert_eq!(detail.owner_serial, owner_serial);
        assert_eq!(detail.name, "Hero");
        assert_eq!(detail.account_name, "acct_hero");

        assert_eq!(detail.stats.strength, 80);
        assert_eq!(detail.stats.dexterity, 70);
        assert_eq!(detail.stats.intelligence, 60);
        assert_eq!(detail.stats.hit_points, 90);
        assert_eq!(detail.stats.mana, 40);
        assert_eq!(detail.stats.stamina, 30);

        assert_eq!(detail.skills.len(), 1);
        let magery = detail.skills.first().ok_or("應有 Magery 技能")?;
        assert_eq!(magery.id, 25);
        assert_eq!(magery.name, "Magery");
        assert!((magery.value - 55.5).abs() < 1e-6);
        assert_eq!(magery.lock_state, CharacterSkillLock::Locked);

        assert_eq!(detail.location.map_id, 0);
        assert_eq!(detail.location.x, 1438);
        assert_eq!(detail.location.y, 1695);
        assert_eq!(detail.location.z, 5);

        assert_eq!(detail.equipped_items.len(), 1);
        assert_eq!(detail.equipped_items[0].serial, Some(0x4000_1000));
        assert_eq!(detail.backpack_items.len(), 2);
        assert_eq!(detail.bank_items.len(), 2);
        assert_eq!(detail.backpack_items[0].serial, Some(0x4000_1001));
        assert_eq!(detail.backpack_items[0].name, "Gold");
        assert_eq!(detail.backpack_items[1].serial, Some(0x4000_1002));
        assert_eq!(detail.bank_items[0].serial, Some(0x4000_1003));
        assert_eq!(detail.bank_items[1].serial, Some(0x4000_1004));
        assert_eq!(detail.backpack_gold, 500);
        assert_eq!(detail.bank_gold, 250);
        assert_eq!(detail.total_gold, 750);

        assert_eq!(detail.houses.len(), 2);
        assert!(detail.houses.iter().all(|house| house.lockdown_count == 1));
        assert!(detail.houses.iter().all(|house| house.secure_count == 1));
        assert!(
            detail
                .houses
                .iter()
                .all(|house| house.aging_state == HouseAgingState::Unknown)
        );
        Ok(())
    }

    #[tokio::test]
    async fn offline_gold_aggregation_excludes_online_characters() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

        let (character_id, _online) = seed_offline_character(&entity_store)?;
        let serial = owner_serial_for_character_id(character_id);
        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );

        let offline = service.collect_offline_gold(&[]).await?;
        assert_eq!(offline.backpack_gold, 500);
        assert_eq!(offline.bank_gold, 250);
        assert_eq!(offline.gold, 750);
        assert_eq!(offline.character_count, 1);

        let excluded = service.collect_offline_gold(&[serial]).await?;
        assert_eq!(excluded, OfflineGoldTotals::default());
        Ok(())
    }

    #[tokio::test]
    async fn online_snapshot_overrides_offline_lookup() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

        let character_id = 0x0000_4321_u64;
        let owner_serial = owner_serial_for_character_id(character_id);
        house_store.save_house(&sample_house(9, owner_serial))?;

        let snapshot = OnlineCharacterSnapshot {
            character_id,
            owner_serial,
            name: "OnlineHero".to_string(),
            account_name: "acct_online".to_string(),
            stats: CharacterStats {
                strength: 100,
                dexterity: 90,
                intelligence: 80,
                hit_points: 120,
                max_hit_points: 130,
                mana: 70,
                max_mana: 75,
                stamina: 65,
                max_stamina: 70,
            },
            skills: vec![CharacterSkill {
                id: 25,
                name: "Magery".to_string(),
                value: 99.9,
                cap: 100.0,
                lock_state: CharacterSkillLock::Up,
            }],
            location: CharacterLocation {
                map_id: 1,
                x: 2000,
                y: 2100,
                z: -5,
            },
            backpack_gold: 111,
            bank_gold: 222,
            equipped_items: vec![CharacterItemSummary {
                serial: Some(0x4000_0004),
                item_id: 0x1517,
                name: "Shirt".to_string(),
                amount: 1,
                hue: 0x0150,
                value: 0,
                weight: 1,
                container_x: None,
                container_y: None,
            }],
            backpack_items: vec![CharacterItemSummary {
                serial: Some(0x4000_0001),
                item_id: ITEM_ID_GOLD,
                name: "Gold".to_string(),
                amount: 111,
                hue: 0,
                value: 0,
                weight: 1,
                container_x: Some(1),
                container_y: Some(2),
            }],
            bank_items: Vec::new(),
        };

        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );
        // 離線資料不存在，但因提供線上快照，查詢不應失敗。
        let detail = service
            .load_character_detail(character_id, Some(snapshot))
            .await?;

        assert!(detail.online);
        assert_eq!(detail.name, "OnlineHero");
        assert_eq!(detail.account_name, "acct_online");
        assert_eq!(detail.stats.strength, 100);
        assert_eq!(detail.location.map_id, 1);
        assert_eq!(detail.location.x, 2000);
        assert_eq!(detail.backpack_gold, 111);
        assert_eq!(detail.bank_gold, 222);
        assert_eq!(detail.total_gold, 333);
        assert_eq!(detail.equipped_items.len(), 1);
        assert_eq!(detail.equipped_items[0].serial, Some(0x4000_0004));
        assert_eq!(detail.backpack_items.len(), 1);
        assert_eq!(detail.backpack_items[0].serial, Some(0x4000_0001));
        assert_eq!(detail.houses.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn missing_offline_character_returns_not_found() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;
        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );

        let result = service.load_character_detail(0x0000_9999, None).await;
        assert!(matches!(
            result,
            Err(CharacterServiceError::NotFound {
                character_id: 0x0000_9999
            })
        ));
        Ok(())
    }
}
