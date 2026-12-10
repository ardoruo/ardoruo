//! 船隻系統領域持久化模型
//!
//! 定義船型、朝向、航行狀態、附屬組件（左右舷梯、舵手 Tillerman、船艙）與
//! SQLite 儲存／重啟重建所需之完整資料結構。
//!
//! `[待確認規格]`：船型對應之 UO Multi ID、組件偏移與擁有權擴充欄位目前採
//! ServUO/ClassicUO 基準預設值並保留可設定／擴充點。

use serde::{Deserialize, Serialize};

/// 船隻類型
///
/// `[待確認規格]`：Multi ID 與尺寸規格可依實際 `.rpx`/Multi 定義檔調整。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ShipType {
    Small = 0,
    SmallDragon = 1,
    Medium = 2,
    MediumDragon = 3,
    Large = 4,
    LargeDragon = 5,
}

impl ShipType {
    /// 轉換為資料庫儲存用整數代碼
    #[must_use]
    pub const fn as_code(self) -> u8 {
        self as u8
    }

    /// 由資料庫整數代碼還原船隻類型
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Small),
            1 => Some(Self::SmallDragon),
            2 => Some(Self::Medium),
            3 => Some(Self::MediumDragon),
            4 => Some(Self::Large),
            5 => Some(Self::LargeDragon),
            _ => None,
        }
    }

    /// 依船型與朝向取得預設 UO Multi ID（`[待確認規格]`）
    #[must_use]
    pub const fn default_multi_id(self, facing: ShipFacing) -> u16 {
        let base = match self {
            Self::Small => 0x0000,
            Self::SmallDragon => 0x0004,
            Self::Medium => 0x0008,
            Self::MediumDragon => 0x000C,
            Self::Large => 0x0010,
            Self::LargeDragon => 0x0014,
        };
        let dir_offset = match facing {
            ShipFacing::North => 0,
            ShipFacing::East => 1,
            ShipFacing::South => 2,
            ShipFacing::West => 3,
        };
        base + dir_offset
    }

    /// 預設顯示名稱
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Small => "Small Ship",
            Self::SmallDragon => "Small Dragon Ship",
            Self::Medium => "Medium Ship",
            Self::MediumDragon => "Medium Dragon Ship",
            Self::Large => "Large Ship",
            Self::LargeDragon => "Large Dragon Ship",
        }
    }
}

/// 船隻朝向（UO 四向船艏方向）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum ShipFacing {
    #[default]
    North = 0,
    East = 2,
    South = 4,
    West = 6,
}

impl ShipFacing {
    /// 轉換為 UO 方向位元值（0/2/4/6）
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 由 UO 方向位元值還原船隻朝向
    #[must_use]
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            0 => Some(Self::North),
            2 => Some(Self::East),
            4 => Some(Self::South),
            6 => Some(Self::West),
            _ => None,
        }
    }

    /// 將基準朝向（North）的相對偏移 `(dx, dy)` 旋轉至目前船隻朝向
    #[must_use]
    pub const fn rotate_offset(self, dx: i32, dy: i32) -> (i32, i32) {
        match self {
            Self::North => (dx, dy),
            Self::East => (-dy, dx),
            Self::South => (-dx, -dy),
            Self::West => (dy, -dx),
        }
    }
}

/// 船隻航行速度檔位（預留 `T-04-06` 航向控制介面）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum ShipSpeed {
    #[default]
    Stop = 0,
    Slow = 1,
    One = 2,
    Full = 3,
}

impl ShipSpeed {
    #[must_use]
    pub const fn as_code(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Stop),
            1 => Some(Self::Slow),
            2 => Some(Self::One),
            3 => Some(Self::Full),
            _ => None,
        }
    }
}

/// 舷梯側別（預留 `T-04-08` 舷梯開關與登離船介面）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PlankSide {
    Left = 0,
    Right = 1,
}

/// 船隻附屬組件類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ShipComponentKind {
    LeftPlank = 0,
    RightPlank = 1,
    Tillerman = 2,
    Hold = 3,
}

impl ShipComponentKind {
    #[must_use]
    pub const fn as_code(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::LeftPlank),
            1 => Some(Self::RightPlank),
            2 => Some(Self::Tillerman),
            3 => Some(Self::Hold),
            _ => None,
        }
    }
}

/// 單一船隻附屬組件持久化紀錄
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipComponentRecord {
    pub serial: u32,
    pub kind: ShipComponentKind,
    pub item_id: u16,
    pub offset_x: i32,
    pub offset_y: i32,
    pub offset_z: i8,
    pub locked: bool,
    pub is_open: bool,
    pub key_id: u16,
    pub name: String,
}

/// 船隻聚合持久化紀錄
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipRecord {
    pub ship_id: u64,
    pub hull_serial: u32,
    pub ship_type: ShipType,
    pub multi_id: u16,
    pub facing: ShipFacing,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    pub owner_serial: u32,
    pub owner_account_id: Option<String>,
    pub co_owners: Vec<u32>,
    pub name: String,
    pub anchored: bool,
    pub speed: ShipSpeed,
    pub target_heading: ShipFacing,
    pub components: Vec<ShipComponentRecord>,
}
