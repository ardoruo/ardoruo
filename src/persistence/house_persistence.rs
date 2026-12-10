//! 房屋系統領域持久化模型（`T-04-02`）
//!
//! 定義房屋 Multi、牆體／地板／門窗／門牌等附屬組件的持久化結構，
//! 供 SQLite 儲存與伺服器重啟後完整重建房屋實體群。
//!
//! `[待確認規格]`：Multi 定義檔格式、元件偏移座標、門牌資料與拆除退契規則目前採
//! 可設定參數與 ServUO/ClassicUO 基準預設值，後續可依 `.rpx`/Multi 定義檔調整。

use serde::{Deserialize, Serialize};

/// 房屋附屬組件類型
///
/// `[待確認規格]`：元件分類與 Multi 定義檔之 graphic 對應仍待規格確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum HouseComponentKind {
    /// 地板
    Floor = 0,
    /// 牆體
    Wall = 1,
    /// 可開關門扇（沿用 `T-01-06` [`DoorComponent`](crate::core::ecs::systems::world_objects::DoorComponent)）
    Door = 2,
    /// 門牌／房屋告示牌
    Sign = 3,
    /// 其他固定裝飾或附屬物
    Fixture = 4,
}

impl HouseComponentKind {
    /// 轉換為資料庫儲存用整數代碼
    #[must_use]
    pub const fn as_code(self) -> u8 {
        self as u8
    }

    /// 由資料庫整數代碼還原組件類型
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Floor),
            1 => Some(Self::Wall),
            2 => Some(Self::Door),
            3 => Some(Self::Sign),
            4 => Some(Self::Fixture),
            _ => None,
        }
    }
}

/// 單一房屋附屬組件持久化紀錄
///
/// 門扇欄位（`closed_item_id`、`open_item_id`、`open_offset_*`、`locked`、`lock_id`、
/// `key_id`）僅在 `kind == Door` 時具意義；其餘組件保留預設值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseComponentRecord {
    pub serial: u32,
    pub kind: HouseComponentKind,
    pub item_id: u16,
    pub offset_x: i32,
    pub offset_y: i32,
    pub offset_z: i8,
    /// 是否註冊至房屋碰撞阻擋（門扇改由 `DoorBlockers` 依開關狀態維護）
    pub blocks_movement: bool,
    /// 門扇關閉圖形（`[待確認規格]`）
    pub closed_item_id: u16,
    /// 門扇開啟圖形（`[待確認規格]`）
    pub open_item_id: u16,
    /// 門扇開啟時 X 位移（`[待確認規格]`）
    pub open_offset_dx: i32,
    /// 門扇開啟時 Y 位移（`[待確認規格]`）
    pub open_offset_dy: i32,
    pub is_open: bool,
    pub locked: bool,
    pub lock_id: u32,
    pub key_id: u16,
    pub name: String,
}

impl HouseComponentRecord {
    /// 建立非門扇組件紀錄（門扇相關欄位使用預設值）
    #[must_use]
    pub fn simple(
        serial: u32,
        kind: HouseComponentKind,
        item_id: u16,
        offset: (i32, i32, i8),
        blocks_movement: bool,
        name: &str,
    ) -> Self {
        Self {
            serial,
            kind,
            item_id,
            offset_x: offset.0,
            offset_y: offset.1,
            offset_z: offset.2,
            blocks_movement,
            closed_item_id: 0,
            open_item_id: 0,
            open_offset_dx: 0,
            open_offset_dy: 0,
            is_open: false,
            locked: false,
            lock_id: 0,
            key_id: 0,
            name: name.to_string(),
        }
    }
}

/// 房屋授權名單角色（`T-04-03`）
///
/// `[待確認規格]`：角色層級與可管理範圍目前採 ServUO 基準（Owner 隱含於房屋擁有者、
/// Co-Owner 可管理 Friend／Ban、Friend 可通過門禁），實際矩陣以
/// [`HouseAccessConfig`](crate::core::ecs::systems::housing_access::HouseAccessConfig) 可調參數為準。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum HouseAccessRole {
    /// 共同所有人
    CoOwner = 0,
    /// 好友
    Friend = 1,
    /// 禁止進入
    Ban = 2,
}

impl HouseAccessRole {
    /// 轉換為資料庫儲存用整數代碼
    #[must_use]
    pub const fn as_code(self) -> u8 {
        self as u8
    }

    /// 由資料庫整數代碼還原授權角色
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::CoOwner),
            1 => Some(Self::Friend),
            2 => Some(Self::Ban),
            _ => None,
        }
    }
}

/// 單一房屋授權名單紀錄（`[待確認規格]`：名單上限由 `HouseAccessLimits` 控制）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HouseAccessEntryRecord {
    /// 被授權／禁止的角色序列號
    pub serial: u32,
    pub role: HouseAccessRole,
}

/// 房屋 Lockdown 物品紀錄（`T-04-04`）
///
/// `[待確認規格]`：Lockdown 數量上限公式、操作入口與自然腐化豁免規則目前採
/// [`HouseItemLockConfig`](crate::core::ecs::systems::housing_items::HouseItemLockConfig)
/// 可調參數，實際規格待確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HouseLockdownRecord {
    /// 被鎖定物品的序列號
    pub serial: u32,
    /// 執行 Lockdown 的角色序列號
    pub locked_by: u32,
}

/// 房屋 Secure 容器紀錄（`T-04-04`）
///
/// `[待確認規格]`：Secure 容器數量上限與各權限層級存取規則目前採可調參數。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HouseSecureRecord {
    /// 被設為 Secure 的容器序列號
    pub serial: u32,
    /// 設定 Secure 的角色序列號
    pub owner_serial: u32,
}

/// 房屋聚合持久化紀錄
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseRecord {
    pub house_id: u64,
    /// 房屋 Multi 主實體序列號
    pub house_serial: u32,
    pub multi_id: u16,
    /// 佔地半寬（供定義缺失時重建預設元件；`[待確認規格]`）
    pub half_width: i32,
    /// 佔地半長（供定義缺失時重建預設元件；`[待確認規格]`）
    pub half_length: i32,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    pub owner_serial: u32,
    pub owner_account_id: Option<String>,
    pub name: String,
    pub components: Vec<HouseComponentRecord>,
    /// 授權名單（Co-Owner／Friend／Ban；`T-04-03`）
    #[serde(default)]
    pub access_list: Vec<HouseAccessEntryRecord>,
    /// Lockdown 物品清單（`T-04-04`）
    #[serde(default)]
    pub lockdowns: Vec<HouseLockdownRecord>,
    /// Secure 容器清單（`T-04-04`）
    #[serde(default)]
    pub secures: Vec<HouseSecureRecord>,
}
