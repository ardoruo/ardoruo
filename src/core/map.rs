//! 六大 UO 地圖（Facet）識別與地圖註冊表（對應任務 `T-01-01`）。
//!
//! 本模組定義與 `crate::core::asset_manager::STANDARD_MAP_SPECS` 索引及尺寸一致的
//! [`MapFacet`] 與 [`MapRegistry`]，作為區域系統、跨地圖傳送、Spawner、船隻放置與寶圖座標驗證之基礎。
//!
//! ## `[待確認規格]` 項目清單
//! - **實質可通行／子區域邊界（`playable_bounds`）**：例如 Felucca／Trammel 東側地城保留區
//!   （`x >= 5120`）與主大陸之劃分，專案既有規格尚未明列，預設為 `None`。
//! - **預設出生點（`default_spawn`）**：各 Facet 之預設出生座標 `(x, y, z)` 尚未於設定檔或規格中明列，
//!   預設為 `None`，禁止於程式碼中捏造座標。
//! - **地圖規則屬性（`MapRules`）**：PvP、房屋建造、Mark／Recall、Gate Travel 與規則集等屬性
//!   尚未於規格中定案，各欄位以 `Option<bool>` 表示並預設為 `None`。

use crate::network::codec::SeasonType;
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// 六大標準 UO 地圖（Facet）識別枚舉。
///
/// 索引順序對齊 `crate::core::asset_manager::STANDARD_MAP_SPECS`（`0..=5`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum MapFacet {
    Felucca = 0,
    Trammel = 1,
    Ilshenar = 2,
    Malas = 3,
    Tokuno = 4,
    TerMur = 5,
}

impl MapFacet {
    /// 地圖總數。
    pub const COUNT: usize = 6;

    /// 全部六大地圖清單（依索引順序 `0..=5`）。
    pub const ALL: [Self; Self::COUNT] = [
        Self::Felucca,
        Self::Trammel,
        Self::Ilshenar,
        Self::Malas,
        Self::Tokuno,
        Self::TerMur,
    ];

    /// 取得 UO 協議地圖索引值（`0..=5`）。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 取得註冊表陣列索引值（`0..6`）。
    pub const fn as_index(self) -> usize {
        self as usize
    }

    /// 由 `u8` 索引轉換為 [`MapFacet`]。
    pub const fn from_index(index: u8) -> Result<Self, MapError> {
        match index {
            0 => Ok(Self::Felucca),
            1 => Ok(Self::Trammel),
            2 => Ok(Self::Ilshenar),
            3 => Ok(Self::Malas),
            4 => Ok(Self::Tokuno),
            5 => Ok(Self::TerMur),
            other => Err(MapError::InvalidMapIndex(other)),
        }
    }

    /// 取得地圖標準顯示名稱。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Felucca => "Felucca",
            Self::Trammel => "Trammel",
            Self::Ilshenar => "Ilshenar",
            Self::Malas => "Malas",
            Self::Tokuno => "Tokuno",
            Self::TerMur => "Ter Mur",
        }
    }

    /// 取得地圖對應的標準設定子目錄名稱（位於 `data/world/<dir_name>/`）。
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Felucca => "felucca",
            Self::Trammel => "trammel",
            Self::Ilshenar => "ilshenar",
            Self::Malas => "malas",
            Self::Tokuno => "tokuno",
            Self::TerMur => "ter_mur",
        }
    }

    /// 取得地圖預設季節（供 `0xBC` 季節封包同步客戶端外觀）。
    ///
    /// - Felucca（Map 0）：`SeasonType::Desolation`（無葉枯樹與陰暗荒蕪色調）。
    /// - Trammel（Map 1）與其他大陸：維持既有 `SeasonType::Summer`，不影響原有顯示。
    pub const fn default_season(self) -> SeasonType {
        match self {
            Self::Felucca => SeasonType::Desolation,
            Self::Trammel | Self::Ilshenar | Self::Malas | Self::Tokuno | Self::TerMur => {
                SeasonType::Summer
            }
        }
    }

    /// 依 UO 地圖索引（`0..=5`）推導預設季節；未知索引安全回退為 `SeasonType::Summer`。
    pub const fn default_season_for_map_id(map_id: u8) -> SeasonType {
        match Self::from_index(map_id) {
            Ok(facet) => facet.default_season(),
            Err(_) => SeasonType::Summer,
        }
    }
}

impl From<MapFacet> for u8 {
    fn from(facet: MapFacet) -> Self {
        facet.as_u8()
    }
}

impl From<MapFacet> for usize {
    fn from(facet: MapFacet) -> Self {
        facet.as_index()
    }
}

impl TryFrom<u8> for MapFacet {
    type Error = MapError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_index(value)
    }
}

impl TryFrom<usize> for MapFacet {
    type Error = MapError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        let index = u8::try_from(value).map_err(|_| MapError::InvalidMapUsizeIndex(value))?;
        Self::from_index(index).map_err(|_| MapError::InvalidMapUsizeIndex(value))
    }
}

impl fmt::Display for MapFacet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 地圖與註冊表相關錯誤。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MapError {
    #[error("無效的地圖索引: {0}（預期 0..=5）")]
    InvalidMapIndex(u8),

    #[error("無效的地圖陣列索引: {0}（預期 0..6）")]
    InvalidMapUsizeIndex(usize),

    #[error("地圖尺寸不可為零: {width}x{height}")]
    InvalidDimensions { width: u16, height: u16 },

    #[error("無效的邊界範圍: ({min_x}, {min_y})..=({max_x}, {max_y})")]
    InvalidBounds {
        min_x: u16,
        min_y: u16,
        max_x: u16,
        max_y: u16,
    },

    #[error("座標 ({x}, {y}) 超出地圖 {facet} 合法邊界 ({width}x{height})")]
    OutOfBounds {
        facet: MapFacet,
        x: i32,
        y: i32,
        width: u16,
        height: u16,
    },

    #[error("地圖 {facet} 的可通行子邊界超出地圖總範圍")]
    PlayableBoundsExceedMap { facet: MapFacet },
}

/// 地圖座標邊界矩形（閉區間 `[min_x, max_x] x [min_y, max_y]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MapBounds {
    min_x: u16,
    min_y: u16,
    max_x: u16,
    max_y: u16,
}

impl MapBounds {
    /// 建立並驗證邊界矩形（須滿足 `min_x <= max_x` 且 `min_y <= max_y`）。
    pub const fn new(min_x: u16, min_y: u16, max_x: u16, max_y: u16) -> Result<Self, MapError> {
        if min_x > max_x || min_y > max_y {
            return Err(MapError::InvalidBounds {
                min_x,
                min_y,
                max_x,
                max_y,
            });
        }
        Ok(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    /// 由地圖寬高建立全圖邊界 `0..=(width - 1), 0..=(height - 1)`。
    pub const fn from_dimensions(width: u16, height: u16) -> Result<Self, MapError> {
        if width == 0 || height == 0 {
            return Err(MapError::InvalidDimensions { width, height });
        }
        Ok(Self {
            min_x: 0,
            min_y: 0,
            max_x: width - 1,
            max_y: height - 1,
        })
    }

    pub const fn min_x(&self) -> u16 {
        self.min_x
    }

    pub const fn min_y(&self) -> u16 {
        self.min_y
    }

    pub const fn max_x(&self) -> u16 {
        self.max_x
    }

    pub const fn max_y(&self) -> u16 {
        self.max_y
    }

    /// 檢查有號整數座標 `(x, y)` 是否落於邊界內（負數座標恆回傳 `false`）。
    pub const fn contains(&self, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        x >= self.min_x as i32
            && x <= self.max_x as i32
            && y >= self.min_y as i32
            && y <= self.max_y as i32
    }

    /// 檢查另一組邊界是否完全包含於本邊界內。
    pub const fn contains_bounds(&self, other: &Self) -> bool {
        other.min_x >= self.min_x
            && other.max_x <= self.max_x
            && other.min_y >= self.min_y
            && other.max_y <= self.max_y
    }
}

/// 預設出生點座標。
///
/// `[待確認規格]`：各 Facet 之預設出生座標尚未於專案規格中明列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpawnPoint {
    x: u16,
    y: u16,
    z: i8,
}

impl SpawnPoint {
    pub const fn new(x: u16, y: u16, z: i8) -> Self {
        Self { x, y, z }
    }

    pub const fn x(&self) -> u16 {
        self.x
    }

    pub const fn y(&self) -> u16 {
        self.y
    }

    pub const fn z(&self) -> i8 {
        self.z
    }
}

/// 地圖規則屬性設定。
///
/// `[待確認規格]`：以下規則屬性於現階段規格中尚未定案，預設皆為 `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MapRules {
    /// `[待確認規格]`：是否允許非合意 PvP／紅名機制。
    pub allow_pvp: Option<bool>,
    /// `[待確認規格]`：是否允許建造房屋。
    pub allow_housing: Option<bool>,
    /// `[待確認規格]`：是否允許使用 Mark／Recall 法術。
    pub allow_recall_mark: Option<bool>,
    /// `[待確認規格]`：是否允許使用 Gate Travel 跨區／跨圖傳送。
    pub allow_gate_travel: Option<bool>,
    /// `[待確認規格]`：是否採用 Felucca 規則集（如偷竊、犯罪旗標等）。
    pub is_felucca_ruleset: Option<bool>,
}

impl MapRules {
    /// 建立全部欄位皆為待確認（`None`）的預設規則。
    pub const fn pending() -> Self {
        Self {
            allow_pvp: None,
            allow_housing: None,
            allow_recall_mark: None,
            allow_gate_travel: None,
            is_felucca_ruleset: None,
        }
    }
}

/// 單一地圖（Facet）之完整註冊定義。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapDefinition {
    facet: MapFacet,
    width: u16,
    height: u16,
    bounds: MapBounds,
    /// `[待確認規格]`：實質可通行／主大陸子邊界（例如排除地城保留區），目前預設 `None`。
    playable_bounds: Option<MapBounds>,
    /// `[待確認規格]`：預設出生點，目前預設 `None`。
    default_spawn: Option<SpawnPoint>,
    /// `[待確認規格]`：地圖規則屬性，目前預設皆為 `None`。
    rules: MapRules,
}

impl MapDefinition {
    fn new_standard(facet: MapFacet, width: u16, height: u16) -> Result<Self, MapError> {
        let bounds = MapBounds::from_dimensions(width, height)?;
        Ok(Self {
            facet,
            width,
            height,
            bounds,
            playable_bounds: None,
            default_spawn: None,
            rules: MapRules::pending(),
        })
    }

    pub const fn facet(&self) -> MapFacet {
        self.facet
    }

    pub const fn name(&self) -> &'static str {
        self.facet.name()
    }

    pub const fn width(&self) -> u16 {
        self.width
    }

    pub const fn height(&self) -> u16 {
        self.height
    }

    pub const fn bounds(&self) -> MapBounds {
        self.bounds
    }

    pub const fn playable_bounds(&self) -> Option<MapBounds> {
        self.playable_bounds
    }

    pub const fn default_spawn(&self) -> Option<SpawnPoint> {
        self.default_spawn
    }

    pub const fn rules(&self) -> MapRules {
        self.rules
    }

    /// 取得本地圖預設季節（供 `0xBC` 季節封包同步）。
    pub const fn default_season(&self) -> SeasonType {
        self.facet.default_season()
    }

    /// 驗證座標 `(x, y)` 是否落於本地圖合法邊界內。
    pub const fn is_valid_coord(&self, x: i32, y: i32) -> bool {
        self.bounds.contains(x, y)
    }

    /// 驗證座標 `(x, y)` 是否落於本地圖合法邊界內，越界時回傳 [`MapError::OutOfBounds`]。
    pub const fn validate_coord(&self, x: i32, y: i32) -> Result<(), MapError> {
        if self.is_valid_coord(x, y) {
            Ok(())
        } else {
            Err(MapError::OutOfBounds {
                facet: self.facet,
                x,
                y,
                width: self.width,
                height: self.height,
            })
        }
    }
}

/// 六大地圖註冊表（依 `MapFacet::as_index()` 固定儲存 6 筆定義）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapRegistry {
    entries: [MapDefinition; MapFacet::COUNT],
}

impl Default for MapRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MapRegistry {
    /// 建立包含六大標準 UO 地圖的註冊表。
    ///
    /// 地圖寬高對齊 `crate::core::asset_manager::STANDARD_MAP_SPECS`：
    /// - Felucca (0): 7168 x 4096
    /// - Trammel (1): 7168 x 4096
    /// - Ilshenar (2): 2304 x 1600
    /// - Malas (3): 2560 x 2048
    /// - Tokuno (4): 1448 x 1448
    /// - Ter Mur (5): 1280 x 4096
    pub fn new() -> Self {
        let entries = [
            Self::build_entry(MapFacet::Felucca, 7168, 4096),
            Self::build_entry(MapFacet::Trammel, 7168, 4096),
            Self::build_entry(MapFacet::Ilshenar, 2304, 1600),
            Self::build_entry(MapFacet::Malas, 2560, 2048),
            Self::build_entry(MapFacet::Tokuno, 1448, 1448),
            Self::build_entry(MapFacet::TerMur, 1280, 4096),
        ];
        Self { entries }
    }

    fn build_entry(facet: MapFacet, width: u16, height: u16) -> MapDefinition {
        // 寬高皆為非零編譯期常數，僅於靜態規格錯誤時可能失敗
        match MapDefinition::new_standard(facet, width, height) {
            Ok(def) => def,
            Err(err) => unreachable!("標準地圖常數規格不可為零: {:?}", err),
        }
    }

    /// 依 [`MapFacet`] 取得地圖定義。
    pub const fn get(&self, facet: MapFacet) -> &MapDefinition {
        &self.entries[facet.as_index()]
    }

    /// 依 `u8` 索引取得地圖定義。
    pub const fn get_by_index(&self, index: u8) -> Result<&MapDefinition, MapError> {
        match MapFacet::from_index(index) {
            Ok(facet) => Ok(self.get(facet)),
            Err(err) => Err(err),
        }
    }

    /// 取得全部六張地圖定義切片。
    pub const fn all(&self) -> &[MapDefinition; MapFacet::COUNT] {
        &self.entries
    }

    /// 檢查座標 `(x, y)` 是否落於指定地圖的合法邊界內。
    pub const fn is_valid_coord(&self, facet: MapFacet, x: i32, y: i32) -> bool {
        self.get(facet).is_valid_coord(x, y)
    }

    /// 驗證座標 `(x, y)` 是否落於指定地圖的合法邊界內。
    pub const fn validate_coord(&self, facet: MapFacet, x: i32, y: i32) -> Result<(), MapError> {
        self.get(facet).validate_coord(x, y)
    }

    /// 依 `u8` 地圖索引檢查座標 `(x, y)` 是否落於合法邊界內。
    pub const fn is_valid_coord_by_index(
        &self,
        index: u8,
        x: i32,
        y: i32,
    ) -> Result<bool, MapError> {
        match self.get_by_index(index) {
            Ok(def) => Ok(def.is_valid_coord(x, y)),
            Err(err) => Err(err),
        }
    }

    /// 依 `u8` 地圖索引驗證座標 `(x, y)` 是否落於合法邊界內。
    pub const fn validate_coord_by_index(&self, index: u8, x: i32, y: i32) -> Result<(), MapError> {
        match self.get_by_index(index) {
            Ok(def) => def.validate_coord(x, y),
            Err(err) => Err(err),
        }
    }

    /// 設定指定地圖之預設出生點（須落於該地圖合法邊界內）。
    pub fn set_default_spawn(
        &mut self,
        facet: MapFacet,
        spawn: Option<SpawnPoint>,
    ) -> Result<(), MapError> {
        let entry = &mut self.entries[facet.as_index()];
        if let Some(point) = spawn {
            entry.validate_coord(point.x() as i32, point.y() as i32)?;
        }
        entry.default_spawn = spawn;
        Ok(())
    }

    /// 設定指定地圖之可通行子邊界（須完全包含於該地圖總邊界內）。
    pub fn set_playable_bounds(
        &mut self,
        facet: MapFacet,
        bounds: Option<MapBounds>,
    ) -> Result<(), MapError> {
        let entry = &mut self.entries[facet.as_index()];
        if let Some(sub) = bounds
            && !entry.bounds.contains_bounds(&sub)
        {
            return Err(MapError::PlayableBoundsExceedMap { facet });
        }
        entry.playable_bounds = bounds;
        Ok(())
    }

    /// 設定指定地圖之規則屬性。
    pub fn set_rules(&mut self, facet: MapFacet, rules: MapRules) {
        self.entries[facet.as_index()].rules = rules;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facet_index_roundtrip_all_six_maps() {
        let expected = [
            (0u8, MapFacet::Felucca, "Felucca"),
            (1u8, MapFacet::Trammel, "Trammel"),
            (2u8, MapFacet::Ilshenar, "Ilshenar"),
            (3u8, MapFacet::Malas, "Malas"),
            (4u8, MapFacet::Tokuno, "Tokuno"),
            (5u8, MapFacet::TerMur, "Ter Mur"),
        ];

        for (idx, facet, name) in expected {
            assert_eq!(facet.as_u8(), idx);
            assert_eq!(facet.as_index(), idx as usize);
            assert_eq!(u8::from(facet), idx);
            assert_eq!(usize::from(facet), idx as usize);
            assert_eq!(MapFacet::from_index(idx), Ok(facet));
            assert_eq!(MapFacet::try_from(idx), Ok(facet));
            assert_eq!(MapFacet::try_from(idx as usize), Ok(facet));
            assert_eq!(facet.name(), name);
            assert_eq!(facet.to_string(), name);
        }

        assert_eq!(MapFacet::ALL.len(), 6);
        assert_eq!(MapFacet::from_index(6), Err(MapError::InvalidMapIndex(6)));
        assert_eq!(
            MapFacet::try_from(255u8),
            Err(MapError::InvalidMapIndex(255))
        );
        assert_eq!(
            MapFacet::try_from(6usize),
            Err(MapError::InvalidMapUsizeIndex(6))
        );
    }

    #[test]
    fn registry_dimensions_and_pending_specs() {
        let registry = MapRegistry::new();

        let expected_dims = [
            (MapFacet::Felucca, 7168, 4096),
            (MapFacet::Trammel, 7168, 4096),
            (MapFacet::Ilshenar, 2304, 1600),
            (MapFacet::Malas, 2560, 2048),
            (MapFacet::Tokuno, 1448, 1448),
            (MapFacet::TerMur, 1280, 4096),
        ];

        for (facet, width, height) in expected_dims {
            let def = registry.get(facet);
            assert_eq!(def.facet(), facet);
            assert_eq!(def.name(), facet.name());
            assert_eq!(def.width(), width);
            assert_eq!(def.height(), height);
            assert_eq!(def.bounds().min_x(), 0);
            assert_eq!(def.bounds().min_y(), 0);
            assert_eq!(def.bounds().max_x(), width - 1);
            assert_eq!(def.bounds().max_y(), height - 1);
            assert_eq!(def.playable_bounds(), None);
            assert_eq!(def.default_spawn(), None);
            assert_eq!(def.rules(), MapRules::pending());
        }
    }

    #[test]
    fn valid_boundary_coordinates_all_facets() {
        let registry = MapRegistry::new();

        for def in registry.all() {
            let facet = def.facet();
            let max_x = (def.width() - 1) as i32;
            let max_y = (def.height() - 1) as i32;

            // 四個角落與中心點皆應合法
            assert!(registry.is_valid_coord(facet, 0, 0));
            assert!(registry.is_valid_coord(facet, max_x, 0));
            assert!(registry.is_valid_coord(facet, 0, max_y));
            assert!(registry.is_valid_coord(facet, max_x, max_y));
            assert!(registry.is_valid_coord(facet, max_x / 2, max_y / 2));

            assert_eq!(registry.validate_coord(facet, max_x, max_y), Ok(()));
            assert_eq!(
                registry.is_valid_coord_by_index(facet.as_u8(), max_x, max_y),
                Ok(true)
            );
            assert_eq!(
                registry.validate_coord_by_index(facet.as_u8(), 0, 0),
                Ok(())
            );
        }
    }

    #[test]
    fn out_of_bounds_coordinates_all_facets() {
        let registry = MapRegistry::new();

        for def in registry.all() {
            let facet = def.facet();
            let width = def.width() as i32;
            let height = def.height() as i32;

            // 負數座標與等於寬高的上界（半開區間外）皆應越界
            let invalid_points = [
                (-1, 0),
                (0, -1),
                (-1, -1),
                (width, 0),
                (0, height),
                (width, height),
                (width + 100, height + 100),
            ];

            for &(x, y) in &invalid_points {
                assert!(!registry.is_valid_coord(facet, x, y));
                assert_eq!(
                    registry.validate_coord(facet, x, y),
                    Err(MapError::OutOfBounds {
                        facet,
                        x,
                        y,
                        width: def.width(),
                        height: def.height(),
                    })
                );
                assert_eq!(
                    registry.is_valid_coord_by_index(facet.as_u8(), x, y),
                    Ok(false)
                );
            }
        }

        assert_eq!(
            registry.is_valid_coord_by_index(6, 0, 0),
            Err(MapError::InvalidMapIndex(6))
        );
        assert_eq!(
            registry.validate_coord_by_index(99, 10, 10),
            Err(MapError::InvalidMapIndex(99))
        );
    }

    #[test]
    fn spawn_and_playable_bounds_validation() {
        let mut registry = MapRegistry::new();

        let valid_spawn = SpawnPoint::new(100, 200, -5);
        assert_eq!(valid_spawn.z(), -5);
        assert_eq!(
            registry.set_default_spawn(MapFacet::Tokuno, Some(valid_spawn)),
            Ok(())
        );
        assert_eq!(
            registry.get(MapFacet::Tokuno).default_spawn(),
            Some(valid_spawn)
        );

        let rules = MapRules {
            allow_pvp: Some(true),
            ..MapRules::pending()
        };
        registry.set_rules(MapFacet::Felucca, rules);
        assert_eq!(registry.get(MapFacet::Felucca).rules(), rules);

        let invalid_spawn = SpawnPoint::new(1448, 0, 0);
        assert_eq!(
            registry.set_default_spawn(MapFacet::Tokuno, Some(invalid_spawn)),
            Err(MapError::OutOfBounds {
                facet: MapFacet::Tokuno,
                x: 1448,
                y: 0,
                width: 1448,
                height: 1448,
            })
        );

        let sub_bounds = MapBounds::new(0, 0, 5119, 4095).unwrap();
        assert_eq!(
            registry.set_playable_bounds(MapFacet::Felucca, Some(sub_bounds)),
            Ok(())
        );

        let exceed_bounds = MapBounds::new(0, 0, 1280, 4095).unwrap();
        assert_eq!(
            registry.set_playable_bounds(MapFacet::TerMur, Some(exceed_bounds)),
            Err(MapError::PlayableBoundsExceedMap {
                facet: MapFacet::TerMur
            })
        );
    }

    #[test]
    fn facet_default_season_uses_desolation_for_felucca_and_preserves_trammel() {
        let registry = MapRegistry::new();

        assert_eq!(MapFacet::Felucca.default_season(), SeasonType::Desolation);
        assert_eq!(
            registry.get(MapFacet::Felucca).default_season(),
            SeasonType::Desolation
        );
        assert_eq!(
            MapFacet::default_season_for_map_id(0),
            SeasonType::Desolation
        );

        assert_eq!(MapFacet::Trammel.default_season(), SeasonType::Summer);
        assert_eq!(
            registry.get(MapFacet::Trammel).default_season(),
            SeasonType::Summer
        );
        assert_eq!(MapFacet::default_season_for_map_id(1), SeasonType::Summer);
        assert_eq!(MapFacet::default_season_for_map_id(255), SeasonType::Summer);
    }
}
