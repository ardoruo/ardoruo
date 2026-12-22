//! 資源管理器，提供統一的資源管理接口。
//!
//! 資源管理器負責載入和管理各種 RPX 資源，包括世界地圖、生物註冊表、物理特徵和字串表。
//! 同時提供無鎖唯讀共享（`Arc<AssetManager>` / `SharedAssetManager`）的多地圖真實地形與靜態物件查詢，
//! 供 Spawn 落地校正與 ECS 移動系統共同使用。

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use bevy_ecs::prelude::Resource;
use lru::LruCache;
use tracing::{debug, error, info, warn};

use super::link_table::{
    IdLinkTable, IdTranslationEntry, LinkTableError, MapLinkTable, MapTranslationEntry,
};
use super::rpx::{MapBlock, ResourceType, RpxError, RpxReader, WorldMapReader};

/// UO High Seas `tiledata.mul` 旗標位元定義
#[allow(dead_code)]
pub mod tile_flags {
    /// 背景裝飾
    pub const BACKGROUND: u64 = 0x0000_0001;
    /// 牆體物件
    pub const WALL: u64 = 0x0000_0010;
    /// 不可通行阻擋
    pub const IMPASSABLE: u64 = 0x0000_0040;
    /// 水域／潮濕
    pub const WET: u64 = 0x0000_0080;
    /// 可站立表面
    pub const SURFACE: u64 = 0x0000_0200;
    /// 橋樑／樓梯可斜向攀升表面
    pub const BRIDGE: u64 = 0x0000_0400;
    /// 樹葉／樹冠（不可站立）
    pub const FOLIAGE: u64 = 0x0002_0000;
    /// 屋頂（不可站立）
    pub const ROOF: u64 = 0x1000_0000;
    // 注意：旗標欄位實際寬度為 u64（`physics-traits.rpx` 每格 8 bytes）。
    // bit 29 以上（例如實測出現的 `0x1_0000_0000`）在本伺服器**未定義語意**，
    // 一律忽略，不得用來放行或阻擋任何通行／站立／生成判斷。
}

/// 玩家人物標準淨空高度（UO Z 單位）
pub const PLAYER_HEIGHT: i32 = 16;
/// 地表／橋樑斜坡單步最大可攀升高度（UO Z 單位）
pub const MAX_STEP_UP: i32 = 16;
/// 純水平靜態樓板（無 `BRIDGE` 旗標）單步最大可攀升高度（UO Z 單位）
///
/// 正常階梯最後一階銜接二樓樓板差值通常為 0～5；設為 8 可順暢上樓，
/// 同時防止角色在門洞／屋簷下從平地一步被吸上頭頂城樓或二樓樓板。
pub const MAX_STATIC_SURFACE_STEP_UP: i32 = 8;
/// 純水平靜態樓板（無 `BRIDGE` 旗標）單步最大可落下高度（UO Z 單位）
///
/// 嚴格小於單層樓淨空（16）與 UO 標準層高（20），防止角色在一樓撞擊護欄或牆緣時
/// 垂直跨層墜落至地下室靜態地板，同時保留由矮台階步下至地板的通行性。
pub const MAX_STATIC_SURFACE_STEP_DOWN: i32 = 12;
/// 單步最大可落下高度（UO Z 單位）
pub const MAX_STEP_DOWN: i32 = 20;
/// 真實 Land 地表單步最大可攀升高度（UO Z 單位）
///
/// 一般道路、橋面與碼頭木板坡度皆在 10 以內；收斂至 UO 慣例值可避免將陡崖
/// 交界處視為階梯而讓角色逐格攀上崖頂（`MAX_STEP_UP` 僅保留給橋樑／斜坡靜態物）。
pub const MAX_LAND_STEP_UP: i32 = 10;
/// 對角步進時，兩側正交鄰格可踏表面與落點的最大高差（UO Z 單位）
///
/// 對角穿越 45° 陡坡角落時，兩個正交鄰格可能各自只差單步高度，卻合計形成
/// 數十單位的落差；額外限制角落高差可阻擋沿崖角斜向逐格攀爬。
pub const MAX_DIAGONAL_CORNER_STEP_Z: i32 = 8;
/// 小型動物標準身高（UO Z 單位）：不高於人形淨空，可鑽過矮門洞但不越過矮牆。
pub const SMALL_CREATURE_HEIGHT: i32 = 8;
/// 小型動物單步最大可攀升高度（UO Z 單位）：低於人形步高，防止沿坡緣／矮牆攀升。
pub const SMALL_CREATURE_STEP_UP: i32 = 6;

/// 生物體型對移動淨空與步高判定的縮放參數。
///
/// 預設 [`MoveBody::PLAYER`] 與既有玩家行為完全一致；小型動物以
/// [`MoveBody::SMALL_ANIMAL`] 將身高與步高壓低於人形上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveBody {
    /// 站立腳底至頭頂的淨空高度
    pub height: i32,
    /// 單步最大可攀升高度
    pub max_step_up: i32,
    /// 單步最大可落下高度
    pub max_step_down: i32,
}

impl MoveBody {
    /// 標準人形（玩家／一般人形 NPC）。
    pub const PLAYER: Self = Self {
        height: PLAYER_HEIGHT,
        max_step_up: MAX_STEP_UP,
        max_step_down: MAX_STEP_DOWN,
    };

    /// 小型動物（老鼠、鳥類、小型獸）。
    pub const SMALL_ANIMAL: Self = Self {
        height: SMALL_CREATURE_HEIGHT,
        max_step_up: SMALL_CREATURE_STEP_UP,
        max_step_down: MAX_LAND_STEP_UP,
    };
}

impl Default for MoveBody {
    fn default() -> Self {
        Self::PLAYER
    }
}
/// 佔位地表「無明確 Surface 支撐」探測時，靜態地板與目標高度的容許漂移（Z 單位）
pub(crate) const MAX_PREFERRED_SPAWN_Z_DRIFT: i32 = 12;
/// 靜態地板鋪設區探測半徑（格）
const NEARBY_STATIC_FLOOR_PROBE_RADIUS: i32 = 4;
/// 探測半徑內至少需具備此數量之同層靜態地板格，才視為地板鋪設區（碼頭／走道／黑色虛空）
const NEARBY_STATIC_FLOOR_MIN_TILES: usize = 4;
/// UO 開放海域標準海平面高度：佔位地表在無靜態地板支撐時，低於或等於此高度視為海面
pub(crate) const PLACEHOLDER_SEA_LEVEL_Z: i32 = -5;
/// 佔位海面缺口偵測半徑：world-map.rpx 全零佔位海岸可能連續數格無水體靜態，
/// 需向外探測鄰近 WET 水片以判定空白佔位格其實位於海面。
const SEA_PROXIMITY_PROBE_RADIUS: i32 = 4;
/// 佔位地表上「地面高台實心承重牆」的最大底緣高度（涵蓋房屋 z=15、城牆 z=20、高台 z=24，排除二樓以上牆體）
const GROUNDED_WALL_MAX_BASE_Z: i32 = 24;

/// 支援的標準 UO 地圖尺寸 `(map_id, width, height)`
const STANDARD_MAP_SPECS: [(u8, u16, u16); 6] = [
    (0, 7168, 4096),
    (1, 7168, 4096),
    (2, 2304, 1600),
    (3, 2560, 2048),
    (4, 1448, 1448),
    (5, 1280, 4096),
];

const LAND_TILE_COUNT: usize = 16_384;
const LAND_GROUPS: usize = LAND_TILE_COUNT / 32;
const LAND_ENTRY_SIZE: usize = 30;
const LAND_GROUP_SIZE: usize = 4 + 32 * LAND_ENTRY_SIZE;
const LAND_SECTION_SIZE: usize = LAND_GROUPS * LAND_GROUP_SIZE;

const ITEM_TILE_COUNT: usize = 65_536;
const ITEM_GROUPS: usize = ITEM_TILE_COUNT / 32;
const ITEM_ENTRY_SIZE: usize = 41;
const ITEM_GROUP_SIZE: usize = 4 + 32 * ITEM_ENTRY_SIZE;
const ITEM_SECTION_SIZE: usize = ITEM_GROUPS * ITEM_GROUP_SIZE;

const STATIC_ENTRY_SIZE: usize = 7;
const MAP_LAND_BLOCK_BYTES: usize = 192;
/// 單張地圖在 `world-map.rpx` 中連續位元組串流的標準切片大小（64 KiB）
const MAP_CHUNK_STREAM_SIZE: u64 = 65_536;
/// 單一 `WorldMap` 的解壓 chunk 有界 LRU 快取上限（2048 × 64 KiB ≈ 128 MiB，按需配置）
const WORLD_MAP_CHUNK_CACHE_CAPACITY: usize = 2048;
const UNPASSABLE_LAND_TERRAIN_IDS: [u16; 2] = [0x0002, 0x01DB];

/// 單一地表（Land）格點取樣結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandTileSample {
    pub terrain_id: u16,
    pub z: i8,
    pub flags: u64,
}

impl LandTileSample {
    /// 判斷此地表取樣是否為 `world-map.rpx` 尚未填入真實地貌與高度的全零佔位資料
    #[inline]
    pub fn is_placeholder(&self) -> bool {
        self.terrain_id == 0 && self.z == 0 && self.flags == 0
    }
}

/// 單一靜態物件（Static）取樣結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticTileSample {
    pub item_id: u16,
    pub z: i8,
    pub height: u8,
    pub hue: u16,
    pub flags: u64,
}

/// 靜態建築牆體格點（供全圖門扇生成器掃描使用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticWallTile {
    pub x: u16,
    pub y: u16,
    pub z: i8,
    pub height: u8,
    pub item_id: u16,
}

/// 指定 `(map_id, x, y)` 格點的完整垂直地層資料（地表 + 該格所有靜態物件）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileColumn {
    pub land: LandTileSample,
    pub statics: Vec<StaticTileSample>,
}

/// 單步移動地形判定結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveStepResolution {
    pub new_z: i8,
}

/// 佔位地表（`world-map.rpx` 全零資料）格點缺乏可站立支撐的原因。
///
/// 移動、站立與生成三關卡共用同一份判定；只有 [`PlaceholderGap::OpenSeaGap`]（開放海域
/// 缺口）可以由 1 格內的陸側乾燥證據放行，其餘情境不得以鄰格乾燥背書，避免地城黑色虛空
/// 或水面上懸空被誤判為岸上走道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaceholderGap {
    /// 具備支撐，不是缺口
    None,
    /// 開放海域缺口（world-map.rpx 全零佔位海岸外側）
    OpenSeaGap,
    /// 水面上懸空、海平面以下、碼頭／岸壁地底、地城黑色虛空、陡峭崖緣
    Unsupported,
}

/// 動態世界物件（World Item，例如門扇、地面擺設）的單格碰撞樣本。
///
/// 與靜態地磚共用同一套「垂直區間重疊」判定：物件佔據
/// `[z, z + effective_height]`，角色佔據 `[standing_z, standing_z + PLAYER_HEIGHT]`，
/// 只有兩區間重疊時才阻擋。因此頭頂天花板上方或橋下空間仍可通行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicObstacle {
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    pub height: u8,
    pub flags: u64,
    /// 門扇是否已開啟；開啟的門扇一律豁免 `IMPASSABLE` 阻擋。
    pub is_open: bool,
}

impl DynamicObstacle {
    /// 取得物件實際佔據高度（橋樑／階梯斜坡僅計 `height / 2`）
    #[inline]
    fn effective_height(&self) -> i32 {
        if (self.flags & tile_flags::BRIDGE) != 0 {
            i32::from(self.height) / 2
        } else {
            i32::from(self.height)
        }
    }

    /// 判斷此物件是否在指定站立高度 `standing_z` 阻擋角色。
    ///
    /// 阻擋條件：未開啟且帶 `IMPASSABLE`，或為純水體（`WET` 且非 `SURFACE`／`BRIDGE`）；
    /// 純可站立平面地板（`SURFACE` 且高度 0、非水體）即使帶 `IMPASSABLE` 亦不阻擋。
    #[inline]
    pub fn blocks_at(&self, standing_z: i32) -> bool {
        if self.is_open {
            return false;
        }
        let is_surface_or_bridge =
            (self.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
        let is_impassable = (self.flags & tile_flags::IMPASSABLE) != 0;
        // 水域（含水木桶水面）阻擋；橋樑／斜坡即使帶 WET 仍視為可通行表面。
        let is_water_blocker =
            (self.flags & tile_flags::WET) != 0 && (self.flags & tile_flags::BRIDGE) == 0;
        // 純可站立平面地板即使帶 IMPASSABLE 也不阻擋（橋樑斜坡亦視為可站立表面）。
        if is_surface_or_bridge && self.height == 0 && !is_water_blocker {
            return false;
        }
        if !is_impassable && !is_water_blocker {
            return false;
        }

        let item_z = i32::from(self.z);
        let head_z = standing_z + PLAYER_HEIGHT;
        let top_z = item_z + self.effective_height();
        if self.effective_height() > 0 {
            item_z < head_z && top_z > standing_z
        } else {
            // 無高度阻擋物（如平面障礙）以底緣是否落在身體區間判斷。
            item_z >= standing_z && item_z < head_z
        }
    }
}

/// 單一格點中可站立表面的內部描述（區分斜坡／地表與純水平樓板）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WalkableSurface {
    z: i8,
    /// 是否為地表或具 `BRIDGE` 旗標之斜坡／階梯表面
    is_ramp_or_land: bool,
    /// 是否為 Land 地表層（含佔位地表的回退地面），供穿透樓板防護判斷
    is_land: bool,
    /// 此表面允許的單步最大攀升高度（依表面類型：真實 Land／橋樑斜坡／純水平樓板）
    max_step_up: i32,
    /// 此表面允許的單步最大落下高度
    max_step_down: i32,
}

/// 啟動階段載入世界資源的摘要資訊
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetLoadSummary {
    pub loaded_maps: Vec<u8>,
    pub total_blocks: usize,
    pub has_tile_data: bool,
}

/// 單張 UO 地圖在共用 `world-map.rpx` / `.map.idx` 中的切片描述
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FacetLayout {
    map_id: u8,
    width: u16,
    height: u16,
    blocks_y: u16,
    block_base: u32,
    block_count: u32,
    chunk_base: u32,
    chunk_count: u32,
}

/// 區塊位元組視圖：未跨 64 KiB chunk 邊界時零拷貝借用快取 chunk，跨頁時才拼接小緩衝
enum BlockSlice {
    Single {
        chunk: Arc<Vec<u8>>,
        start: usize,
        end: usize,
    },
    Stitched(Vec<u8>),
}

impl BlockSlice {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Single { chunk, start, end } => &chunk[*start..*end],
            Self::Stitched(buf) => buf.as_slice(),
        }
    }
}

/// 不可變的 TileData 查找表（解析自 `physics-traits.rpx`）
#[derive(Debug, Clone)]
pub struct TileDataTable {
    land_flags: Vec<u64>,
    item_traits: Vec<(u64, u8)>,
    item_names: Vec<Option<String>>,
}

impl TileDataTable {
    /// 從已載入的 [`PhysicsTraits`] 解壓並建立不可變 [`TileDataTable`]
    pub fn from_physics_traits(traits: &PhysicsTraits) -> AssetResult<Self> {
        if traits.chunk_count() == 0 {
            return Err(AssetError::Other(
                "physics-traits.rpx 不包含任何資料區塊".to_string(),
            ));
        }

        let raw = traits.get_decompressed_chunk(0)?;
        Self::from_raw_bytes(&raw)
    }

    /// 從 High Seas 64-bit `tiledata.mul` 原始位元組建立查詢表
    pub fn from_raw_bytes(raw: &[u8]) -> AssetResult<Self> {
        let min_len = LAND_SECTION_SIZE + ITEM_SECTION_SIZE;
        if raw.len() < min_len {
            return Err(AssetError::Other(format!(
                "TileData 長度不足: 預期至少 {} bytes，實際 {} bytes",
                min_len,
                raw.len()
            )));
        }

        let mut land_flags = Vec::with_capacity(LAND_TILE_COUNT);
        for tid in 0..LAND_TILE_COUNT {
            // UO High Seas Group 0 慣例：tile 0 位於 0..30，header 位於 30..34，tiles 1..31 位於 34..964
            let entry_offset = if tid == 0 {
                0
            } else {
                let grp = tid / 32;
                let idx = tid % 32;
                grp * LAND_GROUP_SIZE + 4 + idx * LAND_ENTRY_SIZE
            };
            let flags = read_u64_le(raw, entry_offset).ok_or_else(|| {
                AssetError::Other(format!("讀取 Land Tile 0x{:04X} 旗標越界", tid))
            })?;
            land_flags.push(flags);
        }

        let mut item_traits = Vec::with_capacity(ITEM_TILE_COUNT);
        let mut item_names = Vec::with_capacity(ITEM_TILE_COUNT);
        for iid in 0..ITEM_TILE_COUNT {
            let grp = iid / 32;
            let idx = iid % 32;
            let entry_offset =
                LAND_SECTION_SIZE + grp * ITEM_GROUP_SIZE + 4 + idx * ITEM_ENTRY_SIZE;
            let flags = read_u64_le(raw, entry_offset).ok_or_else(|| {
                AssetError::Other(format!("讀取 Item Tile 0x{:04X} 旗標越界", iid))
            })?;
            let height = *raw.get(entry_offset + 20).ok_or_else(|| {
                AssetError::Other(format!("讀取 Item Tile 0x{:04X} 高度越界", iid))
            })?;
            let name_bytes = raw
                .get(entry_offset + 21..entry_offset + 41)
                .ok_or_else(|| {
                    AssetError::Other(format!("讀取 Item Tile 0x{:04X} 名稱越界", iid))
                })?;
            let nul_pos = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            let decoded_name = std::str::from_utf8(&name_bytes[..nul_pos])
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            item_traits.push((flags, height));
            item_names.push(decoded_name);
        }

        Ok(Self {
            land_flags,
            item_traits,
            item_names,
        })
    }

    /// 無鎖查詢地表材質旗標
    pub fn land_flags(&self, terrain_id: u16) -> u64 {
        self.land_flags
            .get(usize::from(terrain_id))
            .copied()
            .unwrap_or(0)
    }

    /// 無鎖查詢靜態物件 `(flags, height)`
    pub fn item_trait(&self, item_id: u16) -> (u64, u8) {
        self.item_traits
            .get(usize::from(item_id))
            .copied()
            .unwrap_or((0, 0))
    }

    /// 無鎖查詢靜態物件原始名稱（已 trim，空字串回傳 `None`）
    pub fn item_name(&self, item_id: u16) -> Option<&str> {
        self.item_names
            .get(usize::from(item_id))
            .and_then(|opt| opt.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

fn read_u64_le(data: &[u8], offset: usize) -> Option<u64> {
    let slice = data.get(offset..offset + 8)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

/// 資源管理錯誤
#[derive(Debug)]
pub enum AssetError {
    /// RPX 檔案錯誤
    Rpx(RpxError),
    /// 鏈接表錯誤
    LinkTable(LinkTableError),
    /// 資源未找到
    NotFound(String),
    /// 資源類型不匹配
    TypeMismatch(String),
    /// 其他錯誤
    Other(String),
}

impl From<RpxError> for AssetError {
    fn from(err: RpxError) -> Self {
        AssetError::Rpx(err)
    }
}

impl From<LinkTableError> for AssetError {
    fn from(err: LinkTableError) -> Self {
        AssetError::LinkTable(err)
    }
}

impl std::fmt::Display for AssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AssetError::Rpx(err) => write!(f, "RPX 錯誤: {}", err),
            AssetError::LinkTable(err) => write!(f, "鏈接表錯誤: {}", err),
            AssetError::NotFound(msg) => write!(f, "資源未找到: {}", msg),
            AssetError::TypeMismatch(msg) => write!(f, "資源類型不匹配: {}", msg),
            AssetError::Other(msg) => write!(f, "其他錯誤: {}", msg),
        }
    }
}

impl std::error::Error for AssetError {}

/// 資源管理器的結果類型
pub type AssetResult<T> = Result<T, AssetError>;

/// 世界地圖資源，包含地圖數據、鏈接表、多地圖切片佈局與解壓 chunk LRU 快取
pub struct WorldMap {
    /// 世界地圖讀取器
    reader: WorldMapReader,
    /// 地圖鏈接表
    link_table: Option<MapLinkTable>,
    /// 各 UO 地圖（Map 0 ~ Map 5）的區塊與 chunk 佈局
    facets: Vec<Option<FacetLayout>>,
    /// 每個全域 `block_id` 在連續解壓串流內的位元組長度（`0` 表示延伸至該地圖最末 chunk 結尾）
    block_byte_lengths: Vec<u32>,
    /// 已解壓 64 KiB chunk 的有界 LRU 快取（`abs_chunk -> Arc<Vec<u8>>`）
    chunk_cache: Mutex<LruCache<u32, Arc<Vec<u8>>>>,
}

impl WorldMap {
    /// 創建新的世界地圖資源並驗證多地圖索引佈局
    fn try_new(reader: WorldMapReader, link_table: Option<MapLinkTable>) -> AssetResult<Self> {
        let (facets, block_byte_lengths) = Self::build_facets(&reader, link_table.as_ref())?;
        let cache_cap = NonZeroUsize::MIN.saturating_add(WORLD_MAP_CHUNK_CACHE_CAPACITY - 1);
        Ok(Self {
            reader,
            link_table,
            facets,
            block_byte_lengths,
            chunk_cache: Mutex::new(LruCache::new(cache_cap)),
        })
    }

    fn lock_chunk_cache(&self) -> MutexGuard<'_, LruCache<u32, Arc<Vec<u8>>>> {
        match self.chunk_cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("⚠️ 世界地圖 chunk 快取鎖中毒，強制恢復使用");
                poisoned.into_inner()
            }
        }
    }

    /// 透過有界 LRU 快取取得解壓後的 chunk（Zstd 解壓於鎖外執行，最小化鎖定範圍）
    fn get_cached_chunk(&self, abs_chunk: u32) -> AssetResult<Arc<Vec<u8>>> {
        {
            let mut cache = self.lock_chunk_cache();
            if let Some(hit) = cache.get(&abs_chunk) {
                return Ok(Arc::clone(hit));
            }
        }

        let decompressed = Arc::new(self.reader.get_decompressed_chunk(abs_chunk)?);
        let mut cache = self.lock_chunk_cache();
        cache.put(abs_chunk, Arc::clone(&decompressed));
        Ok(decompressed)
    }

    /// 取得目前常駐於 LRU 快取中的解壓 chunk 數量
    pub fn chunk_cache_len(&self) -> usize {
        self.lock_chunk_cache().len()
    }

    /// 清空解壓 chunk 快取
    pub fn clear_chunk_cache(&self) {
        self.lock_chunk_cache().clear();
    }

    /// 讀取單一區塊的完整位元組（192 bytes 地表 + 靜態物件），透明支援跨越 64 KiB chunk 邊界
    fn read_block_bytes(
        &self,
        facet: FacetLayout,
        abs_chunk: u32,
        offset: usize,
        block_len: u32,
    ) -> Option<BlockSlice> {
        let first_chunk = match self.get_cached_chunk(abs_chunk) {
            Ok(data) => data,
            Err(err) => {
                warn!(
                    "⚠️ 解壓地圖 {} 區塊 (chunk {}) 失敗: {}",
                    facet.map_id, abs_chunk, err
                );
                return None;
            }
        };

        if offset >= first_chunk.len() {
            warn!(
                "⚠️ 地圖 {} chunk {} 偏移 {} 越界 (len {})",
                facet.map_id,
                abs_chunk,
                offset,
                first_chunk.len()
            );
            return None;
        }

        let facet_chunk_end = facet.chunk_base.saturating_add(facet.chunk_count);

        if block_len == 0 {
            let next_chunk_idx = abs_chunk.saturating_add(1);
            if next_chunk_idx >= facet_chunk_end {
                return Some(BlockSlice::Single {
                    end: first_chunk.len(),
                    chunk: first_chunk,
                    start: offset,
                });
            }

            let mut buf = first_chunk[offset..].to_vec();
            let mut cur_idx = next_chunk_idx;
            while cur_idx < facet_chunk_end {
                let next_chunk = match self.get_cached_chunk(cur_idx) {
                    Ok(data) => data,
                    Err(err) => {
                        warn!(
                            "⚠️ 解壓地圖 {} 跨頁尾段區塊 (chunk {}) 失敗: {}",
                            facet.map_id, cur_idx, err
                        );
                        return None;
                    }
                };
                buf.extend_from_slice(&next_chunk);
                cur_idx = cur_idx.saturating_add(1);
            }
            return Some(BlockSlice::Stitched(buf));
        }

        let needed = block_len as usize;
        if let Some(end) = offset.checked_add(needed)
            && end <= first_chunk.len()
        {
            return Some(BlockSlice::Single {
                chunk: first_chunk,
                start: offset,
                end,
            });
        }

        // 區塊跨越 64 KiB chunk 邊界：從後續同地圖 chunk 依序拼接完整區塊資料
        let mut buf = Vec::with_capacity(needed);
        buf.extend_from_slice(&first_chunk[offset..]);
        let mut next_chunk_idx = abs_chunk.saturating_add(1);
        while buf.len() < needed && next_chunk_idx < facet_chunk_end {
            let next_chunk = match self.get_cached_chunk(next_chunk_idx) {
                Ok(data) => data,
                Err(err) => {
                    warn!(
                        "⚠️ 解壓地圖 {} 跨頁後續區塊 (chunk {}) 失敗: {}",
                        facet.map_id, next_chunk_idx, err
                    );
                    return None;
                }
            };
            let remaining = needed - buf.len();
            let take = remaining.min(next_chunk.len());
            buf.extend_from_slice(&next_chunk[..take]);
            next_chunk_idx = next_chunk_idx.saturating_add(1);
        }

        Some(BlockSlice::Stitched(buf))
    }

    fn facet_for_global_block(&self, global_block: u32) -> Option<FacetLayout> {
        self.facets.iter().flatten().copied().find(|facet| {
            global_block >= facet.block_base
                && global_block < facet.block_base.saturating_add(facet.block_count)
        })
    }

    fn build_facets(
        reader: &WorldMapReader,
        link_table: Option<&MapLinkTable>,
    ) -> AssetResult<(Vec<Option<FacetLayout>>, Vec<u32>)> {
        let mut facets = vec![None; STANDARD_MAP_SPECS.len()];
        let Some(table) = link_table else {
            return Ok((facets, Vec::new()));
        };

        let total_entries = table.len();
        let mut block_byte_lengths = vec![0u32; total_entries];
        let mut block_base: u32 = 0;
        let mut chunk_base: u32 = 0;
        let rpx_chunk_total = reader.block_count();

        for &(map_id, width, height) in &STANDARD_MAP_SPECS {
            let blocks_x = width / 8;
            let blocks_y = height / 8;
            let block_count = u32::from(blocks_x) * u32::from(blocks_y);
            let Some(next_block_base) = block_base.checked_add(block_count) else {
                return Err(AssetError::Other("地圖區塊計數溢位".to_string()));
            };
            if (next_block_base as usize) > total_entries {
                break;
            }

            let mut max_rel_chunk: u32 = 0;
            let mut entries: Vec<(u32, u16, u32)> = Vec::with_capacity(block_count as usize);
            for local_bid in 0..block_count {
                let global_bid = block_base + local_bid;
                let entry = table.get_entry(global_bid).ok_or_else(|| {
                    AssetError::NotFound(format!(
                        "地圖 {} 區塊 {} (全域 {}) 缺少鏈接表項目",
                        map_id, local_bid, global_bid
                    ))
                })?;
                if entry.rpx_chunk_index > max_rel_chunk {
                    max_rel_chunk = entry.rpx_chunk_index;
                }
                entries.push((entry.rpx_chunk_index, entry.offset_in_chunk, global_bid));
            }

            let chunk_count = max_rel_chunk.saturating_add(1);
            if chunk_base.saturating_add(chunk_count) > rpx_chunk_total {
                return Err(AssetError::Other(format!(
                    "地圖 {} chunk 範圍 ({}..{}) 超出 world-map.rpx 總 chunk 數 ({})",
                    map_id,
                    chunk_base,
                    chunk_base.saturating_add(chunk_count),
                    rpx_chunk_total
                )));
            }

            // 依連續串流位置 (rel_chunk * 65536 + offset) 排序，跨 chunk 計算每個 block 的真實位元組長度
            entries.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for i in 0..entries.len() {
                let (rel_chunk, offset, global_bid) = entries[i];
                let start_pos = u64::from(rel_chunk) * MAP_CHUNK_STREAM_SIZE + u64::from(offset);
                for &(other_chunk, other_offset, _) in entries.iter().skip(i + 1) {
                    let next_pos =
                        u64::from(other_chunk) * MAP_CHUNK_STREAM_SIZE + u64::from(other_offset);
                    if next_pos > start_pos {
                        let byte_len = (next_pos - start_pos).min(u64::from(u32::MAX)) as u32;
                        if let Some(slot) = block_byte_lengths.get_mut(global_bid as usize) {
                            *slot = byte_len;
                        }
                        break;
                    }
                }
            }

            if let Some(facet_slot) = facets.get_mut(usize::from(map_id)) {
                *facet_slot = Some(FacetLayout {
                    map_id,
                    width,
                    height,
                    blocks_y,
                    block_base,
                    block_count,
                    chunk_base,
                    chunk_count,
                });
            }

            block_base = next_block_base;
            chunk_base = chunk_base.saturating_add(chunk_count);
        }

        // 基本啟動驗證：確認 Map 0 區塊 0 可解壓且包含完整 192 bytes 地表資料
        if let Some(Some(facet0)) = facets.first()
            && facet0.block_count > 0
        {
            let entry0 = table
                .get_entry(facet0.block_base)
                .ok_or_else(|| AssetError::NotFound("Map 0 起始區塊不存在於鏈接表".to_string()))?;
            let chunk_idx = facet0.chunk_base + entry0.rpx_chunk_index;
            let chunk_data = reader.get_decompressed_chunk(chunk_idx)?;
            let off = entry0.offset_in_chunk as usize;
            let slice = chunk_data
                .get(off..off + MAP_LAND_BLOCK_BYTES)
                .ok_or_else(|| {
                    AssetError::Other(format!(
                        "Map 0 起始區塊驗證失敗: chunk {} offset {} 越界 (len {})",
                        chunk_idx,
                        off,
                        chunk_data.len()
                    ))
                })?;
            let _ = MapBlock::from_raw(slice, facet0.block_base)?;
        }

        Ok((facets, block_byte_lengths))
    }

    /// 取得已載入並索引的地圖 ID 清單
    pub fn loaded_map_ids(&self) -> Vec<u8> {
        self.facets
            .iter()
            .filter_map(|opt| opt.map(|f| f.map_id))
            .collect()
    }

    /// 檢查指定地圖 ID 是否已載入並索引
    pub fn has_map(&self, map_id: u8) -> bool {
        self.facets
            .get(usize::from(map_id))
            .is_some_and(Option::is_some)
    }

    /// 取得指定地圖的總區塊數
    pub fn total_indexed_blocks(&self) -> usize {
        self.facets
            .iter()
            .filter_map(|opt| opt.map(|f| f.block_count as usize))
            .sum()
    }

    /// 取得指定地圖的寬高 `(width, height)`
    pub fn map_dimensions(&self, map_id: u8) -> Option<(u16, u16)> {
        self.facets
            .get(usize::from(map_id))
            .and_then(|opt| opt.map(|f| (f.width, f.height)))
    }

    /// 無鎖查詢指定 `(map_id, x, y)` 格點的地表與所有靜態物件資料
    pub fn sample_tile(
        &self,
        map_id: u8,
        x: u16,
        y: u16,
        tile_data: Option<&TileDataTable>,
    ) -> Option<TileColumn> {
        let facet = self.facets.get(usize::from(map_id)).and_then(|f| *f)?;
        if x >= facet.width || y >= facet.height {
            return None;
        }

        let link_table = self.link_table.as_ref()?;
        let bx = u32::from(x / 8);
        let by = u32::from(y / 8);
        let local_block = bx.checked_mul(u32::from(facet.blocks_y))?.checked_add(by)?;
        if local_block >= facet.block_count {
            return None;
        }
        let global_block = facet.block_base.checked_add(local_block)?;
        let entry = link_table.get_entry(global_block)?;
        let abs_chunk = facet.chunk_base.checked_add(entry.rpx_chunk_index)?;
        let offset = entry.offset_in_chunk as usize;
        let block_len = self
            .block_byte_lengths
            .get(global_block as usize)
            .copied()
            .unwrap_or(0);

        let block_bytes = self.read_block_bytes(facet, abs_chunk, offset, block_len)?;
        let bytes = block_bytes.as_bytes();
        let land_slice = bytes.get(..MAP_LAND_BLOCK_BYTES)?;
        let block = match MapBlock::from_raw(land_slice, global_block) {
            Ok(b) => b,
            Err(err) => {
                warn!("⚠️ 解析地圖 {} 區塊 {} 失敗: {}", map_id, global_block, err);
                return None;
            }
        };

        let lx = (x % 8) as usize;
        let ly = (y % 8) as usize;
        let terrain_id = block.terrain_ids[ly][lx];
        let raw_land_z = block.heights[ly][lx];
        let land_flags = tile_data.map(|td| td.land_flags(terrain_id)).unwrap_or(0);
        // 依 ServUO / ClassicUO `GetAverageZ` 由四頂點推導地表高度；全零佔位格維持 0。
        let land_z = if terrain_id == 0 && raw_land_z == 0 && land_flags == 0 {
            raw_land_z
        } else {
            self.average_land_z(map_id, x, y).unwrap_or(raw_land_z)
        };

        let mut statics = Vec::new();
        if let Some(static_bytes) = bytes.get(MAP_LAND_BLOCK_BYTES..) {
            let target_lx = lx as u8;
            let target_ly = ly as u8;
            let (raw_items, _) = static_bytes.as_chunks::<STATIC_ENTRY_SIZE>();
            for raw_item in raw_items {
                let sx = raw_item[2];
                let sy = raw_item[3];
                if sx != target_lx || sy != target_ly {
                    continue;
                }
                let item_id = u16::from_le_bytes([raw_item[0], raw_item[1]]);
                let sz = raw_item[4] as i8;
                let hue = u16::from_le_bytes([raw_item[5], raw_item[6]]);
                let (flags, height) = tile_data.map(|td| td.item_trait(item_id)).unwrap_or((0, 0));
                statics.push(StaticTileSample {
                    item_id,
                    z: sz,
                    height,
                    hue,
                    flags,
                });
            }
        }

        Some(TileColumn {
            land: LandTileSample {
                terrain_id,
                z: land_z,
                flags: land_flags,
            },
            statics,
        })
    }

    /// 讀取單一格點的原始 Land 取樣 `(terrain_id, z)`（僅解碼 192 bytes 地表段，不解析靜態物）
    fn raw_land_sample(&self, map_id: u8, x: u16, y: u16) -> Option<(u16, i8)> {
        let facet = self.facets.get(usize::from(map_id)).and_then(|f| *f)?;
        if x >= facet.width || y >= facet.height {
            return None;
        }
        let link_table = self.link_table.as_ref()?;
        let bx = u32::from(x / 8);
        let by = u32::from(y / 8);
        let local_block = bx.checked_mul(u32::from(facet.blocks_y))?.checked_add(by)?;
        if local_block >= facet.block_count {
            return None;
        }
        let global_block = facet.block_base.checked_add(local_block)?;
        let entry = link_table.get_entry(global_block)?;
        let abs_chunk = facet.chunk_base.checked_add(entry.rpx_chunk_index)?;
        let block_len = self
            .block_byte_lengths
            .get(global_block as usize)
            .copied()
            .unwrap_or(0);
        let block_bytes = self.read_block_bytes(
            facet,
            abs_chunk,
            entry.offset_in_chunk as usize,
            block_len,
        )?;
        let land_slice = block_bytes.as_bytes().get(..MAP_LAND_BLOCK_BYTES)?;
        let block = MapBlock::from_raw(land_slice, global_block).ok()?;
        Some((
            block.terrain_ids[(y % 8) as usize][(x % 8) as usize],
            block.heights[(y % 8) as usize][(x % 8) as usize],
        ))
    }

    /// 依 ServUO `Map.GetAverageZ` 由本格、右、下、右下四頂點計算地表平均高度。
    ///
    /// 取兩組對角線中「高差較小」的一組求平均值（向下取整），避免斜坡與山壁交界
    /// 因單一角落頂點 Z 突變而使落點瞬間墜落。任一頂點為全零佔位或缺塊時回退單格原始 Z。
    fn average_land_z(&self, map_id: u8, x: u16, y: u16) -> Option<i8> {
        let (own_id, own_z) = self.raw_land_sample(map_id, x, y)?;
        let right = self.raw_land_sample(map_id, x.checked_add(1)?, y)?;
        let left = self.raw_land_sample(map_id, x, y.checked_add(1)?)?;
        let bottom = self.raw_land_sample(map_id, x.checked_add(1)?, y.checked_add(1)?)?;
        let corners = [(own_id, own_z), right, left, bottom];
        if corners
            .iter()
            .any(|&(terrain_id, z)| terrain_id == 0 && z == 0)
        {
            return Some(own_z);
        }
        Some(Self::average_land_quad(own_z, left.1, right.1, bottom.1))
    }

    /// `GetAverageZ` 純函式：`z_self`/`z_bottom` 與 `z_left`/`z_right` 兩組對角線取較平緩者平均。
    fn average_land_quad(z_self: i8, z_left: i8, z_right: i8, z_bottom: i8) -> i8 {
        let diagonal_tb = (i32::from(z_self) - i32::from(z_bottom)).abs();
        let diagonal_lr = (i32::from(z_left) - i32::from(z_right)).abs();
        let (a, b) = if diagonal_tb > diagonal_lr {
            (z_left, z_right)
        } else {
            (z_self, z_bottom)
        };
        // 與 ServUO `FloorAverage` 相同：負值總和向下取整，避免 -0.5 被截斷成 0。
        let sum = i32::from(a) + i32::from(b);
        let floor = if sum < 0 { (sum - 1) / 2 } else { sum / 2 };
        floor.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8
    }

    /// 批次掃描指定地圖內所有高牆靜態物件（每個 chunk 僅解壓一次，避免重複解壓開銷）
    pub fn collect_wall_tiles(
        &self,
        map_id: u8,
        min_height: u8,
        tile_data: Option<&TileDataTable>,
    ) -> Vec<StaticWallTile> {
        let Some(facet) = self.facets.get(usize::from(map_id)).and_then(|f| *f) else {
            return Vec::new();
        };
        let Some(link_table) = self.link_table.as_ref() else {
            return Vec::new();
        };
        let blocks_y = u32::from(facet.blocks_y);
        if blocks_y == 0 {
            return Vec::new();
        }

        // 依 (abs_chunk, offset_in_chunk, local_block, global_block) 分組排序，確保每個 chunk 只解壓一次
        let mut jobs: Vec<(u32, u16, u32, u32)> = Vec::with_capacity(facet.block_count as usize);
        for local_block in 0..facet.block_count {
            let Some(global_block) = facet.block_base.checked_add(local_block) else {
                continue;
            };
            let Some(entry) = link_table.get_entry(global_block) else {
                continue;
            };
            let Some(abs_chunk) = facet.chunk_base.checked_add(entry.rpx_chunk_index) else {
                continue;
            };
            let offset = entry.offset_in_chunk as usize;
            let block_len = self
                .block_byte_lengths
                .get(global_block as usize)
                .copied()
                .unwrap_or(0);
            // block_len != 0 且 <= 192 表示該 block 完全沒有 statics，直接略過
            if block_len != 0 && (block_len as usize) <= MAP_LAND_BLOCK_BYTES {
                continue;
            }
            let _ = offset;
            jobs.push((abs_chunk, entry.offset_in_chunk, local_block, global_block));
        }
        jobs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let facet_chunk_end = facet.chunk_base.saturating_add(facet.chunk_count);
        let mut walls = Vec::new();
        let mut current_chunk_idx: Option<u32> = None;
        let mut current_chunk_data: Vec<u8> = Vec::new();
        let mut next_chunk_cache: Option<(u32, Vec<u8>)> = None;
        let mut stitched_buf: Vec<u8> = Vec::new();

        for (abs_chunk, offset_u16, local_block, global_block) in jobs {
            if current_chunk_idx != Some(abs_chunk) {
                if let Some((cached_idx, cached_data)) = next_chunk_cache.take()
                    && cached_idx == abs_chunk
                {
                    current_chunk_data = cached_data;
                    current_chunk_idx = Some(abs_chunk);
                } else {
                    match self.reader.get_decompressed_chunk(abs_chunk) {
                        Ok(data) => {
                            current_chunk_data = data;
                            current_chunk_idx = Some(abs_chunk);
                        }
                        Err(err) => {
                            warn!(
                                "⚠️ 掃描牆體解壓地圖 {} 區塊 {} (chunk {}) 失敗: {}",
                                map_id, global_block, abs_chunk, err
                            );
                            current_chunk_data.clear();
                            current_chunk_idx = Some(abs_chunk);
                            continue;
                        }
                    }
                }
            }

            let offset = offset_u16 as usize;
            if offset >= current_chunk_data.len() {
                continue;
            }
            let block_len = self
                .block_byte_lengths
                .get(global_block as usize)
                .copied()
                .unwrap_or(0);

            let block_slice: &[u8] = if block_len == 0 {
                &current_chunk_data[offset..]
            } else if let Some(end) = offset.checked_add(block_len as usize)
                && end <= current_chunk_data.len()
            {
                &current_chunk_data[offset..end]
            } else {
                let needed = block_len as usize;
                stitched_buf.clear();
                stitched_buf.extend_from_slice(&current_chunk_data[offset..]);
                let mut next_idx = abs_chunk.saturating_add(1);
                while stitched_buf.len() < needed && next_idx < facet_chunk_end {
                    let next_data_ref: Option<&[u8]> = if let Some((cached_idx, ref data)) =
                        next_chunk_cache
                        && cached_idx == next_idx
                    {
                        Some(data.as_slice())
                    } else {
                        match self.reader.get_decompressed_chunk(next_idx) {
                            Ok(data) => {
                                next_chunk_cache = Some((next_idx, data));
                                next_chunk_cache.as_ref().map(|(_, d)| d.as_slice())
                            }
                            Err(err) => {
                                warn!(
                                    "⚠️ 掃描牆體解壓地圖 {} 跨頁區塊 {} (chunk {}) 失敗: {}",
                                    map_id, global_block, next_idx, err
                                );
                                None
                            }
                        }
                    };
                    let Some(next_data) = next_data_ref else {
                        break;
                    };
                    let remaining = needed - stitched_buf.len();
                    let take = remaining.min(next_data.len());
                    stitched_buf.extend_from_slice(&next_data[..take]);
                    next_idx = next_idx.saturating_add(1);
                }
                stitched_buf.as_slice()
            };

            let Some(static_bytes) = block_slice.get(MAP_LAND_BLOCK_BYTES..) else {
                continue;
            };
            if static_bytes.len() < STATIC_ENTRY_SIZE {
                continue;
            }

            let bx = local_block / blocks_y;
            let by = local_block % blocks_y;
            let (raw_items, _) = static_bytes.as_chunks::<STATIC_ENTRY_SIZE>();
            for raw_item in raw_items {
                let item_id = u16::from_le_bytes([raw_item[0], raw_item[1]]);
                let (flags, height) = tile_data.map(|td| td.item_trait(item_id)).unwrap_or((0, 0));
                if (flags & tile_flags::WALL) == 0 || height < min_height {
                    continue;
                }
                let sx = u32::from(raw_item[2]);
                let sy = u32::from(raw_item[3]);
                if sx >= 8 || sy >= 8 {
                    continue;
                }
                let wx = bx * 8 + sx;
                let wy = by * 8 + sy;
                if wx >= u32::from(facet.width) || wy >= u32::from(facet.height) {
                    continue;
                }
                walls.push(StaticWallTile {
                    x: wx as u16,
                    y: wy as u16,
                    z: raw_item[4] as i8,
                    height,
                    item_id,
                });
            }
        }

        walls
    }

    /// 取得指定 ID 的地圖區塊
    ///
    /// 若有鏈接表，優先使用鏈接表進行 block_id → (chunk_index, offset) 映射；
    /// 否則回退到以 block_id 直接作為 chunk index 的舊版模式。
    pub fn get_block(&self, block_id: u32) -> AssetResult<MapBlock> {
        if let Some(ref link_table) = self.link_table {
            let entry = link_table.get_entry(block_id).ok_or_else(|| {
                AssetError::NotFound(format!("Block {} not in link table", block_id))
            })?;
            let offset = entry.offset_in_chunk as usize;
            if let Some(facet) = self.facet_for_global_block(block_id) {
                let abs_chunk = facet
                    .chunk_base
                    .checked_add(entry.rpx_chunk_index)
                    .ok_or_else(|| {
                        AssetError::Other(format!("Block {} chunk 索引溢位", block_id))
                    })?;
                let block_len = self
                    .block_byte_lengths
                    .get(block_id as usize)
                    .copied()
                    .unwrap_or(0);
                let block_bytes = self
                    .read_block_bytes(facet, abs_chunk, offset, block_len)
                    .ok_or_else(|| {
                        AssetError::Other(format!(
                            "Block {}: chunk {} offset {} 無法讀取完整區塊",
                            block_id, abs_chunk, offset
                        ))
                    })?;
                let land_slice = block_bytes
                    .as_bytes()
                    .get(..MAP_LAND_BLOCK_BYTES)
                    .ok_or_else(|| {
                        AssetError::Other(format!(
                            "Block {}: 區塊地表資料不足 (len {})",
                            block_id,
                            block_bytes.as_bytes().len()
                        ))
                    })?;
                return MapBlock::from_raw(land_slice, block_id).map_err(AssetError::Rpx);
            }

            let chunk_idx = entry.rpx_chunk_index;
            let chunk_data = self.get_cached_chunk(chunk_idx)?;
            let block_slice = chunk_data
                .get(offset..offset + MAP_LAND_BLOCK_BYTES)
                .ok_or_else(|| {
                    AssetError::Other(format!(
                        "Block {}: chunk {} offset {} out of bounds (len {})",
                        block_id,
                        chunk_idx,
                        offset,
                        chunk_data.len()
                    ))
                })?;
            MapBlock::from_raw(block_slice, block_id).map_err(AssetError::Rpx)
        } else {
            self.reader.get_block(block_id).map_err(AssetError::from)
        }
    }

    /// 取得區塊數量
    pub fn block_count(&self) -> u32 {
        self.reader.block_count()
    }

    /// 取得指定區塊 ID 的鏈接表項目
    pub fn get_link_entry(&self, block_id: u32) -> Option<MapTranslationEntry> {
        self.link_table
            .as_ref()
            .and_then(|table| table.get_entry(block_id))
    }
}

/// 生物註冊表資源，包含生物數據和 ID 鏈接表
pub struct MobRegistry {
    /// RPX 讀取器
    reader: RpxReader,
    /// ID 鏈接表
    link_table: Option<IdLinkTable>,
}

impl MobRegistry {
    /// 創建新的生物註冊表資源
    fn new(reader: RpxReader, link_table: Option<IdLinkTable>) -> Self {
        Self { reader, link_table }
    }

    /// 取得指定索引的區塊
    pub fn get_chunk(&self, index: u32) -> AssetResult<&[u8]> {
        self.reader.get_chunk(index).map_err(AssetError::from)
    }

    /// 取得並解壓縮指定索引的區塊
    pub fn get_decompressed_chunk(&self, index: u32) -> AssetResult<Vec<u8>> {
        self.reader
            .get_decompressed_chunk(index)
            .map_err(AssetError::from)
    }

    /// 取得區塊數量
    pub fn chunk_count(&self) -> u32 {
        self.reader.chunk_count()
    }

    /// 取得指定內部 ID 的原始 ID
    pub fn get_original_id(&self, internal_id: u32) -> Option<u16> {
        self.link_table
            .as_ref()
            .and_then(|table| table.get_original_id(internal_id))
    }

    /// 取得指定內部 ID 的完整映射項目
    pub fn get_link_entry(&self, internal_id: u32) -> Option<IdTranslationEntry> {
        self.link_table
            .as_ref()
            .and_then(|table| table.get_entry(internal_id))
    }
}

/// 物理特徵資源，包含物理特徵數據
pub struct PhysicsTraits {
    /// RPX 讀取器
    reader: RpxReader,
}

impl PhysicsTraits {
    /// 創建新的物理特徵資源
    fn new(reader: RpxReader) -> Self {
        Self { reader }
    }

    /// 取得指定索引的區塊
    pub fn get_chunk(&self, index: u32) -> AssetResult<&[u8]> {
        self.reader.get_chunk(index).map_err(AssetError::from)
    }

    /// 取得並解壓縮指定索引的區塊
    pub fn get_decompressed_chunk(&self, index: u32) -> AssetResult<Vec<u8>> {
        self.reader
            .get_decompressed_chunk(index)
            .map_err(AssetError::from)
    }

    /// 取得區塊數量
    pub fn chunk_count(&self) -> u32 {
        self.reader.chunk_count()
    }
}

/// 字串表資源，包含字串數據
pub struct StringTable {
    /// RPX 讀取器
    reader: RpxReader,
}

impl StringTable {
    /// 創建新的字串表資源
    fn new(reader: RpxReader) -> Self {
        Self { reader }
    }

    /// 取得指定索引的區塊
    pub fn get_chunk(&self, index: u32) -> AssetResult<&[u8]> {
        self.reader.get_chunk(index).map_err(AssetError::from)
    }

    /// 取得並解壓縮指定索引的區塊
    pub fn get_decompressed_chunk(&self, index: u32) -> AssetResult<Vec<u8>> {
        self.reader
            .get_decompressed_chunk(index)
            .map_err(AssetError::from)
    }

    /// 取得區塊數量
    pub fn chunk_count(&self) -> u32 {
        self.reader.chunk_count()
    }
}

/// 資源類型枚舉
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetType {
    /// 世界地圖
    WorldMap,
    /// 生物註冊表
    MobRegistry,
    /// 物理特徵
    PhysicsTraits,
    /// 字串表
    StringTable,
}

/// 資源緩存項目
#[derive(Clone)]
enum CacheItem {
    /// 世界地圖
    WorldMap(Arc<WorldMap>),
    /// 生物註冊表
    MobRegistry(Arc<MobRegistry>),
    /// 物理特徵
    PhysicsTraits(Arc<PhysicsTraits>),
    /// 字串表
    StringTable(Arc<StringTable>),
}

/// 供沒有真實 `.rpx` 實體檔案的單元／整合測試注入的不可變記憶體地形資料
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct MemoryTerrain {
    maps: HashMap<u8, (u16, u16, i8)>,
    overrides: HashMap<(u8, u16, u16), TileColumn>,
    /// 模擬「地圖範圍內但區塊資料缺失／損毀」之格點
    missing: std::collections::HashSet<(u8, u16, u16)>,
}

#[allow(dead_code)]
impl MemoryTerrain {
    /// 建立空的測試用記憶體地形
    pub fn new() -> Self {
        Self::default()
    }

    /// 新增一張具備預設平坦高度的地圖
    pub fn with_flat_map(mut self, map_id: u8, width: u16, height: u16, default_z: i8) -> Self {
        self.maps.insert(map_id, (width, height, default_z));
        self
    }

    /// 覆寫指定 `(map_id, x, y)` 格點的地表與靜態物件資料
    pub fn with_tile(mut self, map_id: u8, x: u16, y: u16, column: TileColumn) -> Self {
        self.overrides.insert((map_id, x, y), column);
        self
    }

    /// 標記指定格點為缺塊（範圍內但取樣回傳 `None`），供測試缺區回退邏輯
    pub fn with_missing_tile(mut self, map_id: u8, x: u16, y: u16) -> Self {
        self.missing.insert((map_id, x, y));
        self
    }

    fn has_map(&self, map_id: u8) -> bool {
        self.maps.contains_key(&map_id)
    }

    fn map_dimensions(&self, map_id: u8) -> Option<(u16, u16)> {
        self.maps.get(&map_id).map(|&(w, h, _)| (w, h))
    }

    fn loaded_map_ids(&self) -> Vec<u8> {
        let mut ids: Vec<u8> = self.maps.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn sample_tile(&self, map_id: u8, x: u16, y: u16) -> Option<TileColumn> {
        let &(w, h, default_z) = self.maps.get(&map_id)?;
        if x >= w || y >= h {
            return None;
        }
        if self.missing.contains(&(map_id, x, y)) {
            return None;
        }
        if let Some(col) = self.overrides.get(&(map_id, x, y)) {
            return Some(col.clone());
        }
        Some(TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: default_z,
                flags: 0,
            },
            statics: Vec::new(),
        })
    }
}

/// 啟動完成後即不可變的執行期地形來源（無鎖唯讀共享）
enum TerrainWorld {
    Rpx {
        world_map: Arc<WorldMap>,
        tile_data: Option<Arc<TileDataTable>>,
    },
    #[allow(dead_code)]
    Memory(MemoryTerrain),
}

/// 資源管理器，管理所有 RPX 資源與無鎖唯讀地形查詢
pub struct AssetManager {
    /// 資源緩存（僅供通用資源載入使用，不參與熱路徑地形查詢）
    #[allow(dead_code)]
    cache: Mutex<HashMap<PathBuf, CacheItem>>,
    /// 啟動期載入且執行期不可變的世界地形索引
    terrain_world: Option<TerrainWorld>,
    /// 啟動期載入且執行期不可變的 TileData 查找表（供物品名稱等查詢）
    tile_data: Option<Arc<TileDataTable>>,
    /// `statics.cfg` 裝飾靜態物（木桶、纜繩等）的碰撞障礙，供玩家與 NPC 共用
    deco_obstacles: RwLock<HashMap<(u8, u16, u16), Vec<DynamicObstacle>>>,
    /// 佔位海面缺口判定快取：`(map_id, x, y)` -> 最近標準海平面水體靜態的 Chebyshev 距離
    /// （`u32::MAX` 表示探測半徑內無水）。世界地形於啟動後不可變，故可安全長期快取；
    /// 以距離而非布林值快取，讓不同 `radius` 的查詢共用同一份掃描結果。
    water_proximity_cache: RwLock<HashMap<(u8, i32, i32), u32>>,
    /// 佔位乾燥岸帶判定快取：`(map_id, x, y, z)` -> 是否具備陸側乾燥證據
    /// （[`AssetManager::placeholder_touches_dry_land`] 的結果）。移動、站立與生成三關卡
    /// 每個 tick 會對同一格反覆詢問同一個問題（海岸線上約 2 次的 `query_tile` 掃描），
    /// 世界地形於啟動後不可變，故可安全長期快取，避免重複的 11×11 地形掃描與鎖查詢。
    dry_land_anchor_cache: RwLock<HashMap<(u8, i32, i32, i8), bool>>,
}

/// TileData 未標記 `IMPASSABLE`、但實際佔據碼頭落腳格的裝飾素材（如纜繩 0x154D）。
pub const DECO_FORCED_BLOCKERS: &[u16] = &[0x154D];

/// 注入 Bevy ECS 的只讀共享 [`AssetManager`] 資源包裝
#[derive(Resource, Clone)]
pub struct SharedAssetManager(pub Arc<AssetManager>);

impl SharedAssetManager {
    /// 取得內部 `Arc<AssetManager>` 引用
    #[allow(dead_code)]
    pub fn as_arc(&self) -> &Arc<AssetManager> {
        &self.0
    }
}

impl Deref for SharedAssetManager {
    type Target = AssetManager;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<Arc<AssetManager>>();
    assert_send_sync::<SharedAssetManager>();
};

impl AssetManager {
    /// 創建新的資源管理器
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            terrain_world: None,
            tile_data: None,
            deco_obstacles: RwLock::new(HashMap::new()),
            water_proximity_cache: RwLock::new(HashMap::new()),
            dry_land_anchor_cache: RwLock::new(HashMap::new()),
        }
    }

    /// 登錄裝飾靜態物碰撞（冪等）；僅保留實際會阻擋站立者（木桶、帶水木桶、纜繩等）。
    pub fn register_deco_obstacle(&self, map_id: u8, x: u16, y: u16, z: i8, item_id: u16) {
        let Some((mut flags, height)) = self.item_collision_trait(item_id) else {
            return;
        };
        if height == 0 && DECO_FORCED_BLOCKERS.contains(&item_id) {
            flags |= tile_flags::IMPASSABLE;
        }
        let obstacle = DynamicObstacle {
            map_id,
            x: i32::from(x),
            y: i32::from(y),
            z,
            height,
            flags,
            is_open: false,
        };
        self.insert_deco_obstacle(obstacle);
    }

    fn insert_deco_obstacle(&self, obstacle: DynamicObstacle) {
        let (Ok(x), Ok(y)) = (u16::try_from(obstacle.x), u16::try_from(obstacle.y)) else {
            return;
        };
        let map_id = obstacle.map_id;
        let Ok(mut guard) = self.deco_obstacles.write() else {
            return;
        };
        let list = guard.entry((map_id, x, y)).or_default();
        if !list.contains(&obstacle) {
            list.push(obstacle);
        }
    }

    /// 目標格於 `standing_z` 是否被裝飾靜態物阻擋（玩家與 NPC 共用）。
    pub fn deco_blocks_at(&self, map_id: u8, x: i32, y: i32, standing_z: i32) -> bool {
        let (Ok(ux), Ok(uy)) = (u16::try_from(x), u16::try_from(y)) else {
            return false;
        };
        let Ok(guard) = self.deco_obstacles.read() else {
            return false;
        };
        guard
            .get(&(map_id, ux, uy))
            .is_some_and(|v| v.iter().any(|o| o.blocks_at(standing_z)))
    }

    /// 於伺服器啟動階段載入並驗證主世界地圖（`.rpx` + `.map.idx`）與物理特徵（TileData），
    /// 建構完成後回傳無鎖唯讀共享的 `Arc<AssetManager>`。
    pub fn load_world_assets<P: AsRef<Path>>(
        world_map_path: P,
        physics_traits_path: Option<&Path>,
    ) -> AssetResult<Arc<Self>> {
        let world_map_path = world_map_path.as_ref();
        if !world_map_path.exists() {
            return Err(AssetError::NotFound(format!(
                "世界地圖檔案不存在: {}",
                world_map_path.display()
            )));
        }

        let link_table_path = world_map_path.with_extension("map.idx");
        if !link_table_path.exists() {
            return Err(AssetError::NotFound(format!(
                "地圖鏈接表檔案不存在: {}",
                link_table_path.display()
            )));
        }

        info!(
            "🗺️ 正在載入世界地圖與索引: {} / {}",
            world_map_path.display(),
            link_table_path.display()
        );
        let reader = WorldMapReader::open(world_map_path).map_err(|err| {
            AssetError::Other(format!(
                "開啟世界地圖 {} 失敗: {}",
                world_map_path.display(),
                err
            ))
        })?;
        let link_table = MapLinkTable::load(&link_table_path).map_err(|err| {
            AssetError::Other(format!(
                "載入地圖鏈接表 {} 失敗: {}",
                link_table_path.display(),
                err
            ))
        })?;

        let world_map = Arc::new(WorldMap::try_new(reader, Some(link_table))?);
        if !world_map.has_map(0) {
            return Err(AssetError::Other(format!(
                "世界地圖 {} 未包含基礎 Map 0 區塊索引",
                world_map_path.display()
            )));
        }

        let tile_data = if let Some(pt_path) = physics_traits_path {
            if !pt_path.exists() {
                return Err(AssetError::NotFound(format!(
                    "物理特徵檔案不存在: {}",
                    pt_path.display()
                )));
            }
            info!("🧱 正在載入物理特徵表 (TileData): {}", pt_path.display());
            let pt_reader = RpxReader::open(pt_path).map_err(|err| {
                AssetError::Other(format!(
                    "開啟物理特徵檔 {} 失敗: {}",
                    pt_path.display(),
                    err
                ))
            })?;
            if pt_reader.resource_type() != ResourceType::PhysicsTraits {
                return Err(AssetError::TypeMismatch(format!(
                    "資源 {} 不是有效的物理特徵包 (PhysicsTraits)",
                    pt_path.display()
                )));
            }
            let traits = PhysicsTraits::new(pt_reader);
            Some(Arc::new(TileDataTable::from_physics_traits(&traits)?))
        } else {
            None
        };

        let mut cache = HashMap::new();
        cache.insert(
            world_map_path.to_path_buf(),
            CacheItem::WorldMap(Arc::clone(&world_map)),
        );

        let manager = Self {
            cache: Mutex::new(cache),
            deco_obstacles: RwLock::new(HashMap::new()),
            water_proximity_cache: RwLock::new(HashMap::new()),
            dry_land_anchor_cache: RwLock::new(HashMap::new()),
            tile_data: tile_data.clone(),
            terrain_world: Some(TerrainWorld::Rpx {
                world_map,
                tile_data,
            }),
        };

        Ok(Arc::new(manager))
    }

    /// 使用純記憶體地形建構供測試使用的 `Arc<AssetManager>`（無需真實 `.rpx` 檔案）
    #[allow(dead_code)]
    pub fn from_memory_terrain(terrain: MemoryTerrain) -> Arc<Self> {
        Arc::new(Self {
            cache: Mutex::new(HashMap::new()),
            deco_obstacles: RwLock::new(HashMap::new()),
            water_proximity_cache: RwLock::new(HashMap::new()),
            dry_land_anchor_cache: RwLock::new(HashMap::new()),
            tile_data: None,
            terrain_world: Some(TerrainWorld::Memory(terrain)),
        })
    }

    /// 以指定的 [`TileDataTable`] 建構供測試使用的 `Arc<AssetManager>`
    #[cfg(test)]
    pub(crate) fn from_tile_data_for_test(table: TileDataTable) -> Arc<Self> {
        Arc::new(Self {
            cache: Mutex::new(HashMap::new()),
            deco_obstacles: RwLock::new(HashMap::new()),
            water_proximity_cache: RwLock::new(HashMap::new()),
            dry_land_anchor_cache: RwLock::new(HashMap::new()),
            tile_data: Some(Arc::new(table)),
            terrain_world: None,
        })
    }

    /// 查詢指定 `item_id` 在 `TileDataTable` 中的原始名稱（已 trim，無名稱時回傳 `None`）
    pub fn item_name(&self, item_id: u16) -> Option<&str> {
        self.tile_data
            .as_deref()
            .and_then(|td| td.item_name(item_id))
    }

    /// 檢查指定 `map_id` 是否已載入可用地形
    pub fn has_terrain_map(&self, map_id: u8) -> bool {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx { world_map, .. }) => world_map.has_map(map_id),
            Some(TerrainWorld::Memory(mem)) => mem.has_map(map_id),
            None => false,
        }
    }

    /// 取得指定 `map_id` 的地圖尺寸 `(width, height)`
    pub fn terrain_map_dimensions(&self, map_id: u8) -> Option<(u16, u16)> {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx { world_map, .. }) => world_map.map_dimensions(map_id),
            Some(TerrainWorld::Memory(mem)) => mem.map_dimensions(map_id),
            None => None,
        }
    }

    /// 取得所有已載入的地形地圖 ID 清單
    pub fn loaded_terrain_map_ids(&self) -> Vec<u8> {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx { world_map, .. }) => world_map.loaded_map_ids(),
            Some(TerrainWorld::Memory(mem)) => mem.loaded_map_ids(),
            None => Vec::new(),
        }
    }

    /// 批次收集指定地圖內高度 >= `min_height` 的靜態建築牆體格點
    pub fn collect_map_wall_tiles(&self, map_id: u8, min_height: u8) -> Vec<StaticWallTile> {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx {
                world_map,
                tile_data,
            }) => world_map.collect_wall_tiles(map_id, min_height, tile_data.as_deref()),
            Some(TerrainWorld::Memory(mem)) => {
                let mut walls = Vec::new();
                for (&(m, x, y), col) in &mem.overrides {
                    if m != map_id {
                        continue;
                    }
                    for s in &col.statics {
                        if (s.flags & tile_flags::WALL) != 0 && s.height >= min_height {
                            walls.push(StaticWallTile {
                                x,
                                y,
                                z: s.z,
                                height: s.height,
                                item_id: s.item_id,
                            });
                        }
                    }
                }
                walls.sort_unstable_by(|a, b| {
                    a.x.cmp(&b.x)
                        .then_with(|| a.y.cmp(&b.y))
                        .then_with(|| a.z.cmp(&b.z))
                });
                walls
            }
            None => Vec::new(),
        }
    }

    /// 取得已載入世界地形的摘要資訊
    pub fn terrain_summary(&self) -> AssetLoadSummary {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx {
                world_map,
                tile_data,
            }) => AssetLoadSummary {
                loaded_maps: world_map.loaded_map_ids(),
                total_blocks: world_map.total_indexed_blocks(),
                has_tile_data: tile_data.is_some(),
            },
            Some(TerrainWorld::Memory(mem)) => AssetLoadSummary {
                loaded_maps: mem.loaded_map_ids(),
                total_blocks: 0,
                has_tile_data: true,
            },
            None => AssetLoadSummary {
                loaded_maps: Vec::new(),
                total_blocks: 0,
                has_tile_data: false,
            },
        }
    }

    /// 無鎖查詢指定格點 `(map_id, x, y)` 之地層資訊（越界或未載入地圖安全回傳 `None`）
    pub fn query_tile(&self, map_id: u8, x: i32, y: i32) -> Option<TileColumn> {
        if x < 0 || y < 0 {
            return None;
        }
        let Ok(ux) = u16::try_from(x) else {
            return None;
        };
        let Ok(uy) = u16::try_from(y) else {
            return None;
        };

        match &self.terrain_world {
            Some(TerrainWorld::Rpx {
                world_map,
                tile_data,
            }) => world_map.sample_tile(map_id, ux, uy, tile_data.as_deref()),
            Some(TerrainWorld::Memory(mem)) => mem.sample_tile(map_id, ux, uy),
            None => None,
        }
    }

    /// 計算指定格點所有合法可站立的表面高度（包含地表與可通行靜態表面／橋樑，並扣除牆體／水域／淨空不足）
    pub fn resolve_walkable_surfaces(column: &TileColumn) -> Vec<i8> {
        Self::resolve_walkable_surfaces_with_hint(column, column.land.z)
    }

    /// 計算指定格點所有合法可站立的表面高度；當 `land` 為全零佔位資料時，若下方／同高無靜態表面，則沿用 `fallback_land_z`
    fn resolve_walkable_surfaces_with_hint(column: &TileColumn, fallback_land_z: i8) -> Vec<i8> {
        Self::resolve_walkable_surface_entries(column, fallback_land_z)
            .into_iter()
            .map(|s| s.z)
            .collect()
    }

    /// 計算指定格點所有合法可站立的表面項目（保留地表／橋樑斜坡與純水平樓板區分）
    fn resolve_walkable_surface_entries(
        column: &TileColumn,
        fallback_land_z: i8,
    ) -> Vec<WalkableSurface> {
        Self::resolve_walkable_surface_entries_for_height(column, fallback_land_z, PLAYER_HEIGHT)
    }

    /// 依生物淨空高度計算指定格點所有合法可站立表面與其步高限制。
    fn resolve_walkable_surface_entries_for_height(
        column: &TileColumn,
        fallback_land_z: i8,
        body_height: i32,
    ) -> Vec<WalkableSurface> {
        let mut candidates: Vec<(WalkableSurface, Option<usize>)> = Vec::new();

        for (idx, item) in column.statics.iter().enumerate() {
            let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
            let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
            let is_impassable = (item.flags & tile_flags::IMPASSABLE) != 0;
            let is_wet = (item.flags & tile_flags::WET) != 0;
            let is_non_walkable_cover =
                (item.flags & (tile_flags::ROOF | tile_flags::FOLIAGE | tile_flags::WALL)) != 0;
            // 純水體（例如有水的木桶水體、水面）即使帶 SURFACE 也不得作為落腳表面。
            // 牆體（WALL）／屋頂（ROOF）同理：高處牆帽／壓簷／屋簷即使同時帶 SURFACE
            // 且無 BRIDGE（合法樓梯／踏面）旗標，也只能阻擋，不得成為可踏表面。
            if is_surface && !is_impassable && !is_wet && !is_non_walkable_cover {
                let step_offset = if is_bridge {
                    i32::from(item.height) / 2
                } else {
                    i32::from(item.height)
                };
                let top_z = (i32::from(item.z) + step_offset)
                    .clamp(i32::from(i8::MIN), i32::from(i8::MAX))
                    as i8;
                candidates.push((
                    WalkableSurface {
                        z: top_z,
                        is_ramp_or_land: is_bridge,
                        is_land: false,
                        max_step_up: if is_bridge {
                            MAX_STEP_UP
                        } else {
                            MAX_STATIC_SURFACE_STEP_UP
                        },
                        max_step_down: if is_bridge {
                            MAX_STEP_DOWN
                        } else {
                            MAX_STATIC_SURFACE_STEP_DOWN
                        },
                    },
                    Some(idx),
                ));
            }
        }

        let land_blocked = Self::land_blocks_walking(&column.land);
        // 佔位地表（world-map.rpx 全零佔位資料）不代表真實地面，當格內腳底／身體區間
        // 已有可走靜態表面或橋面斜坡時，不額外產生與橋面競爭的「幻象地面」；
        // 但若所有可走靜態表面皆位於頭頂淨空上方（item.z >= fallback_land_z + PLAYER_HEIGHT，
        // 例如城門上方的城樓地板），則保留底層地面 `fallback_land_z` 作為候選，
        // 避免走過門洞／橋下時因候選清單只剩頭頂樓板而被吸上高層。
        if !land_blocked && column.land.is_placeholder() {
            let has_local_walkable_static =
                Self::column_has_local_walkable_static_for_height(
                    column,
                    fallback_land_z,
                    body_height,
                );
            if !has_local_walkable_static {
                candidates.push((
                    WalkableSurface {
                        z: fallback_land_z,
                        is_ramp_or_land: true,
                        is_land: true,
                        max_step_up: MAX_STEP_UP,
                        max_step_down: MAX_STEP_DOWN,
                    },
                    None,
                ));
            }
        } else if !land_blocked {
            // 真實 Land 地表收斂攀升上限至 UO 慣例，避免陡崖交界被當成階梯逐格攀爬。
            candidates.push((
                WalkableSurface {
                    z: column.land.z,
                    is_ramp_or_land: true,
                    is_land: true,
                    max_step_up: MAX_LAND_STEP_UP,
                    max_step_down: MAX_STEP_DOWN,
                },
                None,
            ));
        }

        let mut valid_surfaces: Vec<WalkableSurface> = Vec::new();
        for (cand, src_idx) in candidates {
            let cz = i32::from(cand.z);
            if Self::surface_blocks_column_for_height(column, cz, src_idx, body_height) {
                continue;
            }
            if let Some(existing) = valid_surfaces.iter_mut().find(|s| s.z == cand.z) {
                existing.is_ramp_or_land |= cand.is_ramp_or_land;
                existing.is_land |= cand.is_land;
                // 同高度併格時取較寬鬆的表面限制（例如同高橋面與 Land 疊合）
                existing.max_step_up = existing.max_step_up.max(cand.max_step_up);
                existing.max_step_down = existing.max_step_down.max(cand.max_step_down);
            } else {
                valid_surfaces.push(cand);
            }
        }

        // 佔位地表（world-map.rpx 全零佔位資料）上若所有靜態表面皆被同一格內的
        // 阻擋物（牆基、門檻等）佔據，便不會有任何可站立表面，導致角色在城牆
        // 底下或城牆出入口處卡死。此時只要地表本身在玩家身高範圍內未被阻擋，
        // 即回退到地表高度，保證下水道／城牆下方可通行，不致卡位。
        if valid_surfaces.is_empty() && !land_blocked && column.land.is_placeholder() {
            let cz = i32::from(fallback_land_z);
            if !Self::surface_blocks_column_for_height(column, cz, None, body_height) {
                valid_surfaces.push(WalkableSurface {
                    z: fallback_land_z,
                    is_ramp_or_land: true,
                    is_land: true,
                    max_step_up: MAX_STEP_UP,
                    max_step_down: MAX_STEP_DOWN,
                });
            } else if column.land.z != fallback_land_z
                && !Self::body_level_obstruction(column, i32::from(fallback_land_z))
                && !Self::surface_blocks_column_for_height(
                    column,
                    i32::from(column.land.z),
                    None,
                    body_height,
                )
            {
                // 來源高度被低矮拱楣／石牆過梁壓縮淨空（如 z=10 過道上方 z=20 牆楣）時，
                // 退到佔位地表基準高度（垂直淨空足夠才採用），讓角色降到地面穿過而不卡位
                valid_surfaces.push(WalkableSurface {
                    z: column.land.z,
                    is_ramp_or_land: true,
                    is_land: true,
                    max_step_up: MAX_LAND_STEP_UP,
                    max_step_down: MAX_STEP_DOWN,
                });
            }
        }

        valid_surfaces.sort_unstable_by_key(|s| s.z);
        valid_surfaces
    }

    /// 判斷佔位格內是否存在坐落於 `fallback_land_z` 同層（腳底至頭頂淨空內）的
    /// 可走靜態表面／橋面斜坡；高處牆帽／壓簷／屋簷（WALL／ROOF 覆蓋物）即使帶
    /// SURFACE 也不算本地可走表面。
    fn column_has_local_walkable_static(column: &TileColumn, fallback_land_z: i8) -> bool {
        Self::column_has_local_walkable_static_for_height(column, fallback_land_z, PLAYER_HEIGHT)
    }

    /// 依生物淨空高度判斷同層可走靜態表面／橋面斜坡是否存在。
    fn column_has_local_walkable_static_for_height(
        column: &TileColumn,
        fallback_land_z: i8,
        body_height: i32,
    ) -> bool {
        let min_same_floor_z = i32::from(fallback_land_z) - MAX_STATIC_SURFACE_STEP_DOWN;
        let head_clearance_z = i32::from(fallback_land_z) + body_height;
        column.statics.iter().any(|item| {
            let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
            let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
            let is_impassable = (item.flags & tile_flags::IMPASSABLE) != 0;
            let is_wet = (item.flags & tile_flags::WET) != 0;
            let is_non_walkable_cover =
                (item.flags & (tile_flags::ROOF | tile_flags::FOLIAGE | tile_flags::WALL)) != 0;
            if !is_surface || is_impassable || is_wet || is_non_walkable_cover {
                return false;
            }
            let step_offset = if is_bridge {
                i32::from(item.height) / 2
            } else {
                i32::from(item.height)
            };
            let top_z = i32::from(item.z) + step_offset;
            i32::from(item.z) < head_clearance_z && top_z > min_same_floor_z
        })
    }

    /// 判斷來源高度 `cz` 的身體區間是否被不可通行物直接佔據（物件底緣不高於腳底）。
    /// 僅位於頭頂上方的物件（底緣 > `cz`）不算；且僅有 `WALL` 而無 `IMPASSABLE` 的拱門／門框不阻擋移動。
    fn body_level_obstruction(column: &TileColumn, cz: i32) -> bool {
        column.statics.iter().any(|item| {
            if (item.flags & tile_flags::IMPASSABLE) == 0 {
                return false;
            }
            let sz = i32::from(item.z);
            let top = sz + i32::from(item.height).max(1);
            sz <= cz && top > cz
        })
    }

    /// 判斷地表本身（不可通行地形／水域旗標）是否禁止站立
    #[inline]
    fn land_blocks_walking(land: &LandTileSample) -> bool {
        UNPASSABLE_LAND_TERRAIN_IDS.contains(&land.terrain_id)
            || (land.flags & (tile_flags::IMPASSABLE | tile_flags::WET)) != 0
    }

    /// 判斷指定高度 `cz`（玩家腳底）的站立是否會被 `column` 內靜態物件阻擋；
    /// `skip_idx` 為候選表面自身的索引，檢查時會跳過該物件。
    fn surface_blocks_column(column: &TileColumn, cz: i32, skip_idx: Option<usize>) -> bool {
        Self::surface_blocks_column_for_height(column, cz, skip_idx, PLAYER_HEIGHT)
    }

    /// 依生物淨空高度判斷指定高度 `cz`（腳底）的站立是否會被 `column` 內靜態物件阻擋。
    fn surface_blocks_column_for_height(
        column: &TileColumn,
        cz: i32,
        skip_idx: Option<usize>,
        body_height: i32,
    ) -> bool {
        let head_z = cz + body_height;

        // 佔位地表上坐落於真實高台地面的實心承重牆（如 B 城 z=20 城牆），其底緣以下為實心土層而非地下通道，
        // 禁止低高度角色從牆底鑽入或被壓降回 z=0 穿牆卡死（高於牆頂的城樓走道 skip_idx.is_some() 不受影響）。
        if skip_idx.is_none()
            && column.land.is_placeholder()
            && let Some(wall_z) = Self::lowest_grounded_wall_z(column)
            && cz < i32::from(wall_z) + body_height
        {
            return true;
        }

        for (idx, item) in column.statics.iter().enumerate() {
            if Some(idx) == skip_idx {
                continue;
            }

            let sz = i32::from(item.z);
            let sh = i32::from(item.height);
            let stop = sz + sh;
            let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
            let is_surface_or_bridge =
                (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
            let is_wet = (item.flags & tile_flags::WET) != 0;
            let is_impassable = (item.flags & tile_flags::IMPASSABLE) != 0;
            // 水域物件（含水木桶水面）即使帶 SURFACE 也不可站立；唯有 BRIDGE 斜坡可跨越水面。
            let is_water_blocker = is_wet && !is_bridge;

            // 地表被水域靜態物件覆蓋時不可站立
            if skip_idx.is_none() && is_water_blocker && sz >= cz - 5 && sz < head_z {
                return true;
            }

            // 帶 WALL／ROOF 的實心結構（牆帽／壓簷／屋簷）即使同時帶 SURFACE 也不得被
            // 當成可踏表面：無論腳底高度 `cz` 為何（不限於貼地 cz == 0），其垂直區間
            // 與角色身體重疊即視為阻擋，避免老鼠等小型生物沿低矮牆帽／屋簷逐階往上爬。
            if is_impassable
                && (item.flags & (tile_flags::WALL | tile_flags::ROOF)) != 0
                && sz < head_z
                && stop > cz
            {
                return true;
            }

            // 其他表面／屋頂／樓板位於玩家身高區間內（或同格內部重疊階梯直接覆蓋壓住 cz）造成淨空不足；
            // 首尾相接階梯（sz == cz）不阻擋下階頂面
            if is_surface_or_bridge && sz < head_z {
                let other_top = sz
                    + if (item.flags & tile_flags::BRIDGE) != 0 {
                        sh / 2
                    } else {
                        sh
                    };
                if sz > cz || (sz < cz && other_top > cz) {
                    return true;
                }
            }

            // 不可通行阻擋物／水域佔據玩家身體區間（僅帶 WALL 而無 IMPASSABLE 的拱門／門框不阻擋移動）
            let is_blocking_item = is_impassable || is_water_blocker;
            if is_blocking_item {
                let overlaps = if sh > 0 {
                    sz < head_z && stop > cz
                } else if skip_idx.is_some() && is_wet && !is_impassable {
                    sz > cz && sz < head_z
                } else if skip_idx.is_some() && is_wet {
                    // 站在橋樑／地板表面上方時，不應被下方水體 (sz <= cz) 阻擋
                    sz > cz && sz < head_z
                } else {
                    sz >= cz && sz < head_z
                };
                if overlaps {
                    return true;
                }
            }
        }

        false
    }

    /// 判斷地表是否為水域（具 `WET` 旗標或標準 UO 水域地形 ID）
    #[inline]
    pub(crate) fn is_water_land_tile(land: &LandTileSample) -> bool {
        (land.flags & tile_flags::WET) != 0
            || matches!(land.terrain_id, 0x00A8..=0x00AB | 0x0136..=0x0137)
    }

    /// 判斷靜態物件是否為水體（具 `WET` 旗標或標準 UO 水域靜態 ID）
    #[inline]
    pub(crate) fn is_water_static_tile(item: &StaticTileSample) -> bool {
        (item.flags & tile_flags::WET) != 0
            || matches!(item.item_id, 0x1796..=0x17B2 | 0x346E..=0x3530)
    }

    /// 判斷格點在高度 `iz` 是否存在明確可站立靜態地板／橋樑表面（排除牆體、屋頂與樹冠）
    #[inline]
    pub(crate) fn column_has_explicit_surface_at(column: &TileColumn, iz: i32) -> bool {
        column.statics.iter().any(|item| {
            let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
            let is_blocked_or_cover = (item.flags
                & (tile_flags::IMPASSABLE
                    | tile_flags::ROOF
                    | tile_flags::FOLIAGE
                    | tile_flags::WALL))
                != 0;
            if !is_surface || is_blocked_or_cover {
                return false;
            }
            Self::static_walkable_surface_z(item) == iz
        })
    }

    /// 靜態地板／橋樑的可踏頂面高度（橋樑取半高為斜坡中點，其餘取 `z + height`）
    #[inline]
    fn static_walkable_surface_z(item: &StaticTileSample) -> i32 {
        let step_offset = if (item.flags & tile_flags::BRIDGE) != 0 {
            i32::from(item.height) / 2
        } else {
            i32::from(item.height)
        };
        i32::from(item.z) + step_offset
    }

    /// 探測鄰近格是否屬靜態地板鋪設區（供移動與刷怪共用的碼頭／走道／黑色虛空判定）
    pub(crate) fn has_nearby_static_floor_at_z(&self, map_id: u8, x: i32, y: i32, iz: i32) -> bool {
        let mut nearby_floor_tiles = 0usize;
        for dy in -NEARBY_STATIC_FLOOR_PROBE_RADIUS..=NEARBY_STATIC_FLOOR_PROBE_RADIUS {
            for dx in -NEARBY_STATIC_FLOOR_PROBE_RADIUS..=NEARBY_STATIC_FLOOR_PROBE_RADIUS {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let Some(column) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                let has_floor = column.statics.iter().any(|item| {
                    let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
                    let is_blocked_or_cover = (item.flags
                        & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                        != 0;
                    if !is_surface || is_blocked_or_cover {
                        return false;
                    }
                    let step_offset = if (item.flags & tile_flags::BRIDGE) != 0 {
                        i32::from(item.height) / 2
                    } else {
                        i32::from(item.height)
                    };
                    (i32::from(item.z) + step_offset - iz).abs() <= MAX_PREFERRED_SPAWN_Z_DRIFT
                });
                if has_floor {
                    nearby_floor_tiles += 1;
                    if nearby_floor_tiles >= NEARBY_STATIC_FLOOR_MIN_TILES {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// 判斷佔位地表格點在 `z` 缺乏支撐的**原因**（供三關卡共用判準決定能否由乾燥岸帶放行）。
    ///
    /// 只有 [`PlaceholderGap::OpenSeaGap`]（開放海域缺口）可以由 1 格內的陸側乾燥證據放行；
    /// 其餘情境（水面上懸空、海平面以下、地城／洞穴黑色虛空、陡峭崖緣）一律不得以鄰格乾燥背書。
    fn placeholder_gap_kind(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        z: i8,
    ) -> PlaceholderGap {
        if !column.land.is_placeholder()
            || Self::column_has_explicit_surface_at(column, i32::from(z))
        {
            return PlaceholderGap::None;
        }
        let iz = i32::from(z);
        // 同格疊有純水體靜態（無 Surface／Bridge 支撐）→ 站在水面或水面上空
        if column.statics.iter().any(|item| {
            (item.flags & tile_flags::WET) != 0
                && (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) == 0
                && i32::from(item.z) < iz + PLAYER_HEIGHT
        }) {
            return PlaceholderGap::Unsupported;
        }
        let is_classic_dungeon_space = map_id <= 1 && x >= 5120 && y < 2304;
        let has_open_sea_placeholder = matches!(map_id, 0 | 1 | 4) && !is_classic_dungeon_space;
        if has_open_sea_placeholder && iz <= PLACEHOLDER_SEA_LEVEL_Z {
            return PlaceholderGap::Unsupported;
        }
        // 開放海域缺口：world-map.rpx 以全零佔位地表重建 Felucca/Trammel 海岸，海面空白格
        // 可能完全沒有水體靜態（如 Britain 碼頭外側 1437,1753 缺 0x17xx 水片），此時
        // `iz` 會是 0（佔位地面）而非海平面 -5，若不額外攔截就會被當成可站立陸地，
        // 讓陸地 NPC 從碼頭步上海面且 `npc_water_recovery` 判定為合法而不再歸巢。
        // 判定：空白佔位格（無地板／牆體等結構靜態）且鄰近存在低於腳底的水體靜態 → 海面。
        // 鄰近建築（WALL／ROOF）只有在「水域仍在 3 格內」時才視為岸上走道；建築緊貼海岸
        // （如 Britain 碼頭南側房舍）時外側空白格仍屬外海，否則 NPC 會沿建築南側走到海面。
        let shoreline_is_near =
            self.has_nearby_sea_water(map_id, x, y, SEA_PROXIMITY_PROBE_RADIUS);
        let shoreline_is_adjacent =
            self.has_nearby_sea_water(map_id, x, y, SEA_PROXIMITY_PROBE_RADIUS - 1);
        let building_anchored = self.has_nearby_ground_building(map_id, x, y, iz, 2)
            || Self::column_has_ground_building(column, z);
        if has_open_sea_placeholder
            && shoreline_is_near
            && !(building_anchored && !shoreline_is_adjacent)
            && column.statics.iter().all(|item| {
                (item.flags
                    & (tile_flags::SURFACE
                        | tile_flags::BRIDGE
                        | tile_flags::IMPASSABLE
                        | tile_flags::WALL
                        | tile_flags::ROOF
                        | tile_flags::FOLIAGE))
                    == 0
            })
            && !self.has_nearby_walkable_pavement(map_id, x, y, iz, 2)
        {
            return PlaceholderGap::OpenSeaGap;
        }
        if (is_classic_dungeon_space || (has_open_sea_placeholder && iz < 0))
            && self.has_nearby_static_floor_at_z(map_id, x, y, iz)
        {
            return PlaceholderGap::Unsupported;
        }
        // 無地板覆蓋卻緊鄰低處水域（落差 > 10）＝陡峭岸壁／懸崖邊緣
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let Some(neighbor) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                let neighbor_has_walkable_surface = neighbor.statics.iter().any(|item| {
                    (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0
                        && (item.flags
                            & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                            == 0
                });
                if neighbor_has_walkable_surface {
                    continue;
                }
                if neighbor
                    .statics
                    .iter()
                    .any(|item| (item.flags & tile_flags::WET) != 0 && iz - i32::from(item.z) > 10)
                {
                    return PlaceholderGap::Unsupported;
                }
            }
        }
        PlaceholderGap::None
    }

    /// 佔位地表格點於 `z` 是否**缺乏可站立支撐**——移動、站立與生成三關卡共用的唯一判準。
    ///
    /// 判定流程：先由 [`Self::placeholder_gap_kind`] 分類缺口成因——
    /// `None`（有支撐）、`OpenSeaGap`（距海 [`SEA_PROXIMITY_PROBE_RADIUS`] 格內且無鋪面的
    /// 開放海域缺口，可被陸側證據豁免）、`Unsupported`（純水面／海面以下／岸壁地底等
    /// 絕對不可站立者）。只有 `OpenSeaGap` 會再看 [`Self::placeholder_touches_dry_land`]
    /// 是否提供陸側證據（1 格內同層乾燥鄰格、同層可站立鋪面，或同層貼地 `WALL`／`ROOF`）。
    ///
    /// 移動、站立與生成三關卡共用同一份證據等級（不再有「移動端寬鬆、站立端嚴格」的
    /// 第四套判準），避免出現「走得上去卻站不住」而讓 NPC 在落點與原位之間乒乓傳送。
    /// 疑似海面缺口唯一可被豁免的方式是 [`Self::placeholder_touches_dry_land`] 提供
    /// 的同層陸側證據，對三個呼叫端一視同仁。
    pub(crate) fn placeholder_land_support_missing(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        z: i8,
    ) -> bool {
        match self.placeholder_gap_kind(map_id, x, y, column, z) {
            PlaceholderGap::None => false,
            PlaceholderGap::OpenSeaGap => {
                !self.placeholder_touches_dry_land(map_id, x, y, column, z)
            }
            PlaceholderGap::Unsupported => true,
        }
    }

    /// 佔位地表格點的「回聲高度」驗證（**站立與生成專用**，移動端不需要）。
    ///
    /// `try_resolve_spawn_z` 對沒有本地可走表面的佔位格，會把呼叫端請求的 `z` 原樣回聲成
    /// 表面高度，因此請求高度本身必須自證合法：若它既不是本格自身佔位地面高度，
    /// `infer_placeholder_ground_z` 也推導不出可站地面，半徑 2 內又沒有任何可站立鋪面／
    /// 木板／真實地面，即屬懸浮於外海／虛空的高度（如 Britain 碼頭外側 `(1432,1751,10)`），
    /// 不得站立或生成。反之若鄰近有同層鋪面（如 Felucca `(1591,1653,10)`、
    /// `(1400,1622,28)`），該高度是移動端為避免角色沉入真實地表以下而保留的合法座標。
    ///
    /// 移動端無須呼叫：`can_move_step` 的落腳高度是自己由 `pick_reachable_surface_for_body`
    /// 解出的，不存在「請求高度憑空懸空」的情形。
    pub(crate) fn placeholder_echo_height_is_unsupported(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        z: i8,
    ) -> bool {
        let iz = i32::from(z);
        column.land.is_placeholder()
            && iz != i32::from(column.land.z)
            && self
                .infer_placeholder_ground_z(map_id, x, y, column, z, None)
                .is_none()
            && !self.has_nearby_walkable_pavement(map_id, x, y, iz, 2)
    }

    /// 判斷佔位格是否為「緊鄰實陸的乾燥岸上泥土地／沙岸帶」：
    /// 落腳高度須等於該格自身 Land 高度，且鄰格具備同層乾地或岸邊建築等陸側證據。
    /// 供移動落點驗證與站立／生成驗證共用；不放行水體、海面高度以下或無陸側證據的海面缺口。
    pub(crate) fn placeholder_touches_dry_land(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        z: i8,
    ) -> bool {
        if !column.land.is_placeholder() || column.land.z != z {
            return false;
        }
        let key = (map_id, x, y, z);
        if let Ok(guard) = self.dry_land_anchor_cache.read()
            && let Some(&cached) = guard.get(&key)
        {
            return cached;
        }
        let anchored = self.compute_placeholder_touches_dry_land(map_id, x, y, i32::from(z));
        if let Ok(mut guard) = self.dry_land_anchor_cache.write() {
            guard.insert(key, anchored);
        }
        anchored
    }

    /// 實際計算 [`Self::placeholder_touches_dry_land`] 的結果（無快取）。
    ///
    /// 先掃 1 格內 8 個鄰格（9 次 `query_tile`）：貼地建築或同層可站立鋪面／實陸即可立即
    /// 放行，只有候選鄰格可能貼近開放海面時才展開 [`SEA_PROXIMITY_PROBE_RADIUS`]+1 的 11×11
    /// 開放海面掃描，避免每個 tick 對每格海岸都做 121 次地形查詢。
    ///
    /// 關鍵區別：探測圈內**確實存在開放海面**時，光憑「鄰格附近沒有水面」不足以證明陸側
    /// （真實 Felucca 海面水片稀疏，距海 4～5 格的空白格也會被看成乾燥鄰格，如 Britain 碼頭
    /// 外側 (1436,1748)），必須具備同層貼地建築、同層可站立鋪面或同層實陸等**正面陸側證據**；
    /// 反之探測圈內沒有任何開放海面（水體全被碼頭木板／橋樑覆蓋，或根本無水）時，同層空白
    /// 鄰格本身即為唯一可用的內陸訊號。
    fn compute_placeholder_touches_dry_land(&self, map_id: u8, x: i32, y: i32, iz: i32) -> bool {
        let mut inland_neighbors = 0usize;
        let mut has_positive_land_evidence = false;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (nx, ny) = (x + dx, y + dy);
                let Some(neighbor) = self.query_tile(map_id, nx, ny) else {
                    continue;
                };
                // 鄰格為實陸（非佔位）時不列入「空白內陸鄰格」計數：實陸本身已由
                // `has_nearby_walkable_pavement` 在缺口判定中作為岸上鋪面證據處理，
                // 此處只負責在「確實存在開放海面」時要求結構性正面證據。
                if !neighbor.land.is_placeholder() {
                    continue;
                }
                if i32::from(neighbor.land.z) != iz {
                    continue;
                }
                // 建築外牆／屋簷（WALL／ROOF）本身即為「陸側」證據：碼頭木板跨向緊貼
                // 建築的乾燥泥土／岸邊交界時，該鄰格常同時帶有牆體或屋簷靜態片。建築
                // 需同層坐落（樑柱底緣不低於水面、不高於落腳處一個身高），避免把遠處
                // 高樓／深水樁誤當岸帶。
                if Self::placeholder_has_ground_building(&neighbor, iz) {
                    return true;
                }
                if neighbor.statics.iter().any(|item| {
                    (item.flags
                        & (tile_flags::SURFACE
                            | tile_flags::BRIDGE
                            | tile_flags::IMPASSABLE
                            | tile_flags::ROOF
                            | tile_flags::FOLIAGE))
                        != 0
                }) {
                    // 同層可站立鋪面（木棧道／石板）亦為正面陸側證據
                    if neighbor.statics.iter().any(|item| {
                        (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0
                            && (item.flags
                                & (tile_flags::IMPASSABLE
                                    | tile_flags::ROOF
                                    | tile_flags::FOLIAGE
                                    | tile_flags::WALL))
                                == 0
                            && !Self::is_water_static_tile(item)
                            && Self::static_walkable_surface_z(item) == iz
                    }) {
                        has_positive_land_evidence = true;
                    }
                    continue;
                }
                inland_neighbors += 1;
            }
        }
        if inland_neighbors == 0 && !has_positive_land_evidence {
            return false;
        }
        let open_water = self.collect_open_sea_water(map_id, x, y);
        if open_water.is_empty() {
            // 探測圈內沒有任何開放海面：所有覆蓋水體都在結構底下，同層空白鄰格即為內陸訊號
            return true;
        }
        // 探測圈內確實存在開放海面 → 需正面陸側證據才放行
        has_positive_land_evidence
    }

    /// 收集 `(x, y)` 周圍 `SEA_PROXIMITY_PROBE_RADIUS + 1` 格內「未被結構覆蓋的標準海平面水體」座標
    fn collect_open_sea_water(&self, map_id: u8, x: i32, y: i32) -> Vec<(i32, i32)> {
        let reach = SEA_PROXIMITY_PROBE_RADIUS + 1;
        let mut open_water: Vec<(i32, i32)> = Vec::new();
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let Some(col) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                if col.statics.iter().any(|item| {
                    (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0
                }) {
                    continue;
                }
                if col.statics.iter().any(|item| {
                    Self::is_water_static_tile(item)
                        && i32::from(item.z) <= PLACEHOLDER_SEA_LEVEL_Z
                }) {
                    open_water.push((x + dx, y + dy));
                }
            }
        }
        open_water
    }

    /// 判斷佔位地表格點自身是否帶有坐落於地面層的建築外牆／屋簷（`WALL`／`ROOF`，非水域），
    /// 作為「此空白佔位格屬岸上走道、非開放海面缺口」的直接證據。
    ///
    /// 僅接受底緣不高於落腳處 `z` 的貼地建築：高處牆楣／屋簷不得把海面缺口抬成岸帶。
    fn column_has_ground_building(column: &TileColumn, z: i8) -> bool {
        let iz = i32::from(z);
        column.statics.iter().any(|item| {
            (item.flags & (tile_flags::WALL | tile_flags::ROOF)) != 0
                && (item.flags & tile_flags::WET) == 0
                && i32::from(item.z) <= iz
        })
    }

    /// 判斷鄰格是否帶有同層坐落的建築外牆／屋簷（`WALL`／`ROOF`，非水域）。
    ///
    /// `iz` 為落腳高度；牆基／屋簷底緣不得低於水面（`PLACEHOLDER_SEA_LEVEL_Z`），
    /// 且不得高於落腳處一個玩家身高以上，避免把遠處高樓或深水樁誤認為岸帶證據。
    fn placeholder_has_ground_building(neighbor: &TileColumn, iz: i32) -> bool {
        neighbor.statics.iter().any(|item| {
            if (item.flags & (tile_flags::WALL | tile_flags::ROOF)) == 0
                || (item.flags & tile_flags::WET) != 0
            {
                return false;
            }
            let sz = i32::from(item.z);
            // 底緣不得低於海平面，亦不得高於落腳處一個玩家身高（高處屋簷／
            // 桅杆／深水樁不得把外海空白格誤判為岸帶證據）
            sz >= PLACEHOLDER_SEA_LEVEL_Z && sz <= iz + PLAYER_HEIGHT
        })
    }

    /// 判斷佔位地表格點周圍 `radius` 內是否存在標準海平面（`z <= PLACEHOLDER_SEA_LEVEL_Z`）的水體靜態，
    /// 作為「此空白佔位格其實是海面缺口」的證據。最近距離以 `(map_id, x, y)` 快取，
    /// 讓半徑 4（是否鄰海）與半徑 3（是否貼海）等查詢共用同一次掃描。
    fn has_nearby_sea_water(&self, map_id: u8, x: i32, y: i32, radius: i32) -> bool {
        self.nearest_sea_water_distance(map_id, x, y) <= radius.max(0) as u32
    }

    /// 回傳距 `(x, y)` 最近的標準海平面水體靜態的 Chebyshev 距離（探測上限
    /// [`SEA_PROXIMITY_PROBE_RADIUS`]）；探測範圍內無水時回傳 `u32::MAX`。
    fn nearest_sea_water_distance(&self, map_id: u8, x: i32, y: i32) -> u32 {
        let key = (map_id, x, y);
        if let Ok(guard) = self.water_proximity_cache.read()
            && let Some(&cached) = guard.get(&key)
        {
            return cached;
        }
        let mut nearest = u32::MAX;
        let reach = SEA_PROXIMITY_PROBE_RADIUS;
        'scan: for dy in -reach..=reach {
            for dx in -reach..=reach {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let cheb = dx.abs().max(dy.abs());
                if cheb as u32 >= nearest {
                    continue;
                }
                let Some(column) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                if column.statics.iter().any(|item| {
                    Self::is_water_static_tile(item)
                        && i32::from(item.z) <= PLACEHOLDER_SEA_LEVEL_Z
                }) {
                    nearest = cheb as u32;
                    if nearest == 1 {
                        break 'scan;
                    }
                }
            }
        }
        if let Ok(mut guard) = self.water_proximity_cache.write() {
            guard.insert(key, nearest);
        }
        nearest
    }

    /// 判斷佔位地表格點周圍 `radius` 內是否存在同層（`z == iz`）的明確可站立鋪面，
    /// 作為「此空白佔位格位於岸上」的證據。僅有牆體／屋頂等立體建築不足以證明可行走，
    /// 否則建築緊貼海岸時（如 Britain 碼頭外側）會把外海空白格誤判為可站立陸地。
    fn has_nearby_walkable_pavement(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        iz: i32,
        radius: i32,
    ) -> bool {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let Some(column) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                if !column.land.is_placeholder()
                    && !Self::is_water_land_tile(&column.land)
                    && i32::from(column.land.z) == iz
                {
                    return true;
                }
                if column.statics.iter().any(|item| {
                    (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0
                        && (item.flags
                            & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                            == 0
                        && !Self::is_water_static_tile(item)
                        // 以「可踏頂面」比對而非靜態片底緣：木板／橋樑的 `z` 只是板底，
                        // 用底緣比對會把板下（如 z=-3）誤認成同層鋪面而放行水面上空。
                        && Self::static_walkable_surface_z(item) == iz
                }) {
                    return true;
                }
            }
        }
        false
    }

    /// 判斷佔位地表格點周圍 `radius` 內是否存在**坐落於同層（`iz`）的貼地建築**（非水域
    /// `WALL`／`ROOF`），作為「即使貼海仍屬岸上走道」的輔助證據。
    ///
    /// 高度界線沿用 [`Self::placeholder_has_ground_building`]：牆基／屋簷底緣不得低於
    /// `PLACEHOLDER_SEA_LEVEL_Z`、亦不得高於落腳處一個玩家身高，避免把遠處高樓或深水樁
    /// 誤認為岸帶證據（無高度限制的廣域掃描會讓二樓屋簷替外海空白格背書）。
    fn has_nearby_ground_building(&self, map_id: u8, x: i32, y: i32, iz: i32, radius: i32) -> bool {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let Some(column) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                if Self::placeholder_has_ground_building(&column, iz) {
                    return true;
                }
            }
        }
        false
    }

    /// 判斷指定水面高度 `wz` 是否會被同一格的非水域實心靜態物件（碼頭地板、礁岩、牆體等）阻擋
    fn water_surface_blocks_column(column: &TileColumn, wz: i32, skip_idx: Option<usize>) -> bool {
        let head_z = wz + PLAYER_HEIGHT;

        for (idx, item) in column.statics.iter().enumerate() {
            if Some(idx) == skip_idx || Self::is_water_static_tile(item) {
                continue;
            }

            let sz = i32::from(item.z);
            let sh = i32::from(item.height);
            let stop = sz + sh.max(1);
            let is_solid_surface = (item.flags
                & (tile_flags::SURFACE
                    | tile_flags::BRIDGE
                    | tile_flags::ROOF
                    | tile_flags::FOLIAGE))
                != 0;
            let is_blocking = (item.flags & (tile_flags::WALL | tile_flags::IMPASSABLE)) != 0;

            // 水面覆蓋了碼頭／陸地地板／低矮橋樑等非水域表面，壓縮淨空或覆蓋水面
            if is_solid_surface && sz >= wz - 2 && sz < head_z {
                return true;
            }

            // 礁岩、岸壁、牆體等不可通行靜態阻擋物與水生生物身體區間重疊
            if is_blocking && sz < head_z && stop > wz {
                return true;
            }
        }

        false
    }

    /// 計算指定格點所有合法可游動的水面高度（涵蓋海域地表與水域靜態物件，並扣除礁岩／碼頭／牆體阻擋）
    pub fn resolve_water_surfaces(column: &TileColumn) -> Vec<i8> {
        let mut candidates: Vec<(i8, Option<usize>)> = Vec::new();

        for (idx, item) in column.statics.iter().enumerate() {
            if Self::is_water_static_tile(item) {
                let top_z = (i32::from(item.z) + i32::from(item.height))
                    .clamp(i32::from(i8::MIN), i32::from(i8::MAX))
                    as i8;
                candidates.push((top_z, Some(idx)));
            }
        }

        if Self::is_water_land_tile(&column.land) {
            candidates.push((column.land.z, None));
        }

        let mut valid_surfaces = Vec::new();
        for (cand_z, src_idx) in candidates {
            if Self::water_surface_blocks_column(column, i32::from(cand_z), src_idx) {
                continue;
            }
            if !valid_surfaces.contains(&cand_z) {
                valid_surfaces.push(cand_z);
            }
        }
        valid_surfaces.sort_unstable();
        valid_surfaces
    }

    /// 查詢指定格點完整地層資訊（越界或未載入地圖回傳 `None`），供腳本唯讀查詢
    pub fn get_tile_info(&self, map_id: u8, x: i32, y: i32) -> Option<TileColumn> {
        self.query_tile(map_id, x, y)
    }

    /// 3D 視線檢查：沿 `from`→`to` 線性步進（不含起訖格），
    /// 若途經格點存在 `WALL` / `IMPASSABLE` 靜態物件且射線高度落於其範圍內則視為阻擋。
    /// 越界或未載入地圖之格點視為不阻擋；起訖座標越界則回傳 `false`。
    pub fn has_line_of_sight(&self, map_id: u8, from: (i32, i32, i8), to: (i32, i32, i8)) -> bool {
        const EYE_HEIGHT: i32 = 5;
        if self.query_tile(map_id, from.0, from.1).is_none()
            || self.query_tile(map_id, to.0, to.1).is_none()
        {
            return false;
        }
        let dx = i64::from(to.0) - i64::from(from.0);
        let dy = i64::from(to.1) - i64::from(from.1);
        let dz = i64::from(to.2) - i64::from(from.2);
        let steps = dx.abs().max(dy.abs());
        if steps <= 1 {
            return true;
        }
        let half = steps / 2;
        let lerp = |start: i64, delta: i64, i: i64| -> i64 {
            let num = delta * i;
            start
                + if num >= 0 {
                    (num + half) / steps
                } else {
                    (num - half) / steps
                }
        };
        for i in 1..steps {
            let x = lerp(i64::from(from.0), dx, i);
            let y = lerp(i64::from(from.1), dy, i);
            let z = lerp(i64::from(from.2), dz, i) as i32 + EYE_HEIGHT;
            let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) else {
                return false;
            };
            let Some(column) = self.query_tile(map_id, x, y) else {
                continue;
            };
            let blocked = column.statics.iter().any(|s| {
                (s.flags & (tile_flags::WALL | tile_flags::IMPASSABLE)) != 0
                    && i32::from(s.z) <= z
                    && z < i32::from(s.z) + i32::from(s.height.max(1))
            });
            if blocked {
                return false;
            }
        }
        true
    }

    /// 彙整出生座標可用於站立的表面高度清單（共用表面解析與頭頂樓板規則）
    fn collect_spawn_surfaces(column: &TileColumn, fallback_z: i8) -> Vec<i8> {
        let mut surfaces = Self::resolve_walkable_surfaces_with_hint(column, fallback_z);
        // 與移動步進共用「頭頂樓板下方地面」規則，避免出生／傳送被放到牆頂而與地面移動 Z 分歧
        if let Some(ground_z) = Self::resolve_ground_below_overhead_floors(
            column,
            i32::from(fallback_z),
            fallback_z,
            &surfaces,
            MoveBody::PLAYER,
        ) {
            surfaces.push(ground_z);
            surfaces.sort_unstable();
        }
        surfaces
    }

    /// 佔位格自身無任何同層可走靜態表面時的出生參考地面：掃描鄰近 8 格的合法
    /// 靜態地板（排除牆帽／壓簷／屋簷／水域／不可通行靜態），取頂面最接近
    /// `fallback_z`、且鄰格自身可站立、本格亦具備身高淨空者。用於避免
    /// `try_resolve_spawn_z` 於佔位格無本地表面時直接回聲 `fallback_z`
    /// （尤其 z=0）把 NPC 壓進低於真實鋪面的地面；無鄰近地板時回傳 `None`
    /// 由呼叫端退回原 `fallback_z`。
    fn neighbor_floor_spawn_hint_z(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        fallback_z: i8,
    ) -> Option<i8> {
        if !column.land.is_placeholder() || Self::land_blocks_walking(&column.land) {
            return None;
        }
        if Self::column_has_local_walkable_static(column, fallback_z) {
            return None;
        }
        let fb = i32::from(fallback_z);
        let mut best: Option<(i32, i8)> = None;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let Some(ncol) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                for (idx, item) in ncol.statics.iter().enumerate() {
                    let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
                    let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
                    if !is_surface
                        || (item.flags & tile_flags::IMPASSABLE) != 0
                        || (item.flags & tile_flags::WET) != 0
                        || (item.flags
                            & (tile_flags::ROOF | tile_flags::FOLIAGE | tile_flags::WALL))
                            != 0
                    {
                        continue;
                    }
                    let step_offset = if is_bridge {
                        i32::from(item.height) / 2
                    } else {
                        i32::from(item.height)
                    };
                    let top_z = i32::from(item.z) + step_offset;
                    let cand = top_z.clamp(i32::from(i8::MIN), i32::from(i8::MAX));
                    // 呼叫端已提供非零高度（登入／傳送／存檔載入）時，該高度即為權威落點：
                    // 鄰格較高結構（如 Britain 街邊木階頂面 z=12）不得把實體向上吸附，
                    // 否則平坦街道 z=10 會被鄰格階梯拉高。僅 `fallback_z == 0`（佔位地表
                    // 回聲、無可信高度）時才需要以鄰格地板墊高避免沉入真實鋪面。
                    if fb != 0 && cand > fb {
                        continue;
                    }
                    // 與 `infer_placeholder_ground_z` 同款防護：不得把地面層角色拉進
                    // 地下室負高度，也不得把地面層 NPC 拉上二樓牆楣／屋頂（>= 18）。
                    if fb >= 0 && cand < 0 {
                        continue;
                    }
                    if fb < 18 && cand >= 18 {
                        continue;
                    }
                    // 鄰格地板自身須可站立，且本格於該高度須具備身高淨空
                    if Self::surface_blocks_column(&ncol, top_z, Some(idx)) {
                        continue;
                    }
                    if Self::surface_blocks_column(column, top_z, None) {
                        continue;
                    }
                    let diff = (cand - fb).abs();
                    if best.is_none_or(|(prev_diff, _)| diff < prev_diff) {
                        best = Some((diff, cand as i8));
                    }
                }
            }
        }
        best.map(|(_, z)| z)
    }

    /// 嘗試解析出生座標的合法可站立 Z 高度；若該格無地圖資料或無任何可站立表面則回傳 `None`（不寫入警告）
    pub fn try_resolve_spawn_z(&self, map_id: u8, x: u16, y: u16, fallback_z: i8) -> Option<i8> {
        let column = self.query_tile(map_id, i32::from(x), i32::from(y))?;
        let effective_fallback = self
            .infer_placeholder_ground_z(
                map_id,
                i32::from(x),
                i32::from(y),
                &column,
                fallback_z,
                None,
            )
            .or_else(|| {
                // 佔位格無本地可走表面時優先參考鄰近合法靜態地板高度，
                // 避免直接回聲 fallback_z（尤其 z=0）把出生實體壓進真實鋪面之下。
                self.neighbor_floor_spawn_hint_z(
                    map_id,
                    i32::from(x),
                    i32::from(y),
                    &column,
                    fallback_z,
                )
            })
            .unwrap_or(fallback_z);
        let surfaces = Self::collect_spawn_surfaces(&column, effective_fallback);
        if surfaces.is_empty() {
            return None;
        }
        let fb = i32::from(effective_fallback);
        surfaces
            .into_iter()
            .min_by_key(|&sz| ((i32::from(sz) - fb).abs(), sz))
    }

    /// 驗證指定格點於高度 `z` 是否為陸地生物可站立表面。
    ///
    /// 純 `Wet` 水域（地表或無 `Surface`／`Bridge` 支撐的水體靜態）一律視為非法；
    /// 水面上的木棧道／橋樑等具明確 `Surface`／`Bridge` 旗標者仍允許站立。
    pub fn is_land_standable_at(&self, map_id: u8, x: u16, y: u16, z: i8) -> bool {
        let Some(column) = self.query_tile(map_id, i32::from(x), i32::from(y)) else {
            return false;
        };
        let iz = i32::from(z);
        let has_explicit_surface = Self::column_has_explicit_surface_at(&column, iz);

        if Self::is_water_land_tile(&column.land) && !has_explicit_surface {
            return false;
        }
        // 三關卡共用判準：先做零 `query_tile` 的低成本檢查（同格裸水體靜態），再交給
        // `placeholder_land_support_missing`（與 `can_move_step`、`is_spawn_tile_clear`
        // 完全同源的缺口判定 + 同層陸側證據放行）。
        if !has_explicit_surface
            && (column
                .statics
                .iter()
                .any(|item| (item.flags & tile_flags::WET) != 0)
                || self.placeholder_land_support_missing(
                    map_id,
                    i32::from(x),
                    i32::from(y),
                    &column,
                    z,
                ))
        {
            return false;
        }
        // 懸空回聲高度（無鄰近同層鋪面支撐的 fallback echo，如 Britain 碼頭外側
        // (1432,1751,10)）：與 `is_spawn_tile_clear` 共用同一份判準，避免生成端放行、
        // 站立端拒絕的不一致（R6）。
        if self.placeholder_echo_height_is_unsupported(
            map_id,
            i32::from(x),
            i32::from(y),
            &column,
            z,
        ) {
            return false;
        }

        self.try_resolve_spawn_z(map_id, x, y, z)
            .is_some_and(|surface_z| (i32::from(surface_z) - iz).abs() <= 2)
    }

    /// 佔位地表（`world-map.rpx` 無真實 Land 層）下判定水域格點是否遭陸地建築／碼頭／樹冠／障礙靜態片覆蓋
    fn placeholder_water_blocked(column: &TileColumn, wz: i32) -> bool {
        if Self::water_surface_blocks_column(column, wz, None) {
            return true;
        }
        column.statics.iter().any(|item| {
            !Self::is_water_static_tile(item)
                && (item.flags
                    & (tile_flags::SURFACE
                        | tile_flags::BRIDGE
                        | tile_flags::WALL
                        | tile_flags::IMPASSABLE
                        | tile_flags::ROOF
                        | tile_flags::FOLIAGE))
                    != 0
        })
    }

    /// 驗證指定格點在高度 `z` 是否為合法可游動水面（支援真實水域地表／靜態水體，以及佔位地圖的開放負高度海面）
    pub fn is_valid_water_surface_at(&self, map_id: u8, x: u16, y: u16, z: i8) -> bool {
        let Some(column) = self.query_tile(map_id, i32::from(x), i32::from(y)) else {
            return false;
        };
        if Self::resolve_water_surfaces(&column).contains(&z) {
            return true;
        }
        column.land.is_placeholder()
            && z < 0
            && !Self::placeholder_water_blocked(&column, i32::from(z))
    }

    /// 嘗試解析水生生物出生座標的合法水面 Z 高度；若該格無地圖資料或非可游動水域則回傳 `None`
    pub fn try_resolve_water_spawn_z(
        &self,
        map_id: u8,
        x: u16,
        y: u16,
        fallback_z: i8,
    ) -> Option<i8> {
        let column = self.query_tile(map_id, i32::from(x), i32::from(y))?;
        let surfaces = Self::resolve_water_surfaces(&column);
        if !surfaces.is_empty() {
            let fb = i32::from(fallback_z);
            return surfaces
                .into_iter()
                .min_by_key(|&sz| ((i32::from(sz) - fb).abs(), sz));
        }
        // world-map.rpx 佔位地表無真實 Land 旗標時，開放海域為全零佔位格且無非水域靜態障礙，
        // 允許沿用負海拔基準高度（如 UO 標準海平面 z = -5）作為水面高度
        if column.land.is_placeholder()
            && fallback_z < 0
            && !Self::placeholder_water_blocked(&column, i32::from(fallback_z))
        {
            return Some(fallback_z);
        }
        None
    }

    /// 檢查從 `(x, y, z)` 是否至少能向周圍 8 方向之一合法步進，避免將玩家放在牆頂或四面受阻的孤立格點。
    fn can_escape_from(&self, map_id: u8, x: u16, y: u16, z: i8) -> bool {
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if self
                    .can_move_step(
                        map_id,
                        i32::from(x),
                        i32::from(y),
                        z,
                        i32::from(x) + dx,
                        i32::from(y) + dy,
                    )
                    .is_some()
                {
                    return true;
                }
            }
        }
        false
    }

    /// 登入落腳點校準：優先沿用原座標並校正 Z；若該格不可站立或四面皆無法步進，
    /// 於周圍 1～2 格內挑選最近的可站立且可移動格（距離相同時依 y、x 排序以保持確定性）。
    /// 無地圖資料或周圍皆不可站立時，回傳原座標與 `resolve_spawn_z` 的安全回退高度。
    pub fn resolve_login_position(&self, map_id: u8, x: u16, y: u16, z: i8) -> (u16, u16, i8) {
        if self
            .query_tile(map_id, i32::from(x), i32::from(y))
            .is_none()
        {
            return (x, y, z);
        }
        let origin_surface = self.try_resolve_spawn_z(map_id, x, y, z);
        if let Some(sz) = origin_surface
            && self.can_escape_from(map_id, x, y, sz)
        {
            return (x, y, sz);
        }
        let mut best_escapable: Option<(i32, u16, u16, i8)> = None;
        let mut best_standable: Option<(i32, u16, u16, i8)> = None;
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (nx, ny) = (i32::from(x) + dx, i32::from(y) + dy);
                let (Ok(nx), Ok(ny)) = (u16::try_from(nx), u16::try_from(ny)) else {
                    continue;
                };
                let Some(sz) = self.try_resolve_spawn_z(map_id, nx, ny, z) else {
                    continue;
                };
                let dist = dx * dx + dy * dy;
                let cand = (dist, ny, nx, sz);
                if self.can_escape_from(map_id, nx, ny, sz) {
                    if best_escapable.is_none_or(|b| (cand.0, cand.1, cand.2) < (b.0, b.1, b.2)) {
                        best_escapable = Some(cand);
                    }
                } else if best_standable.is_none_or(|b| (cand.0, cand.1, cand.2) < (b.0, b.1, b.2))
                {
                    best_standable = Some(cand);
                }
            }
        }
        if let Some((_, ny, nx, sz)) = best_escapable {
            warn!(
                "⚠️ 登入座標 ({}, {}, map={}) 受阻或無法移動，改用鄰近落腳點 ({}, {}, z={})",
                x, y, map_id, nx, ny, sz
            );
            return (nx, ny, sz);
        }
        if let Some(sz) = origin_surface {
            return (x, y, sz);
        }
        match best_standable {
            Some((_, ny, nx, sz)) => {
                warn!(
                    "⚠️ 登入座標 ({}, {}, map={}) 被阻擋，改用鄰近落腳點 ({}, {}, z={})",
                    x, y, map_id, nx, ny, sz
                );
                (nx, ny, sz)
            }
            None => (x, y, self.resolve_spawn_z(map_id, x, y, z)),
        }
    }

    /// 計算玩家進入世界時的落地 Z 高度（與移動系統共用同一套表面解析）
    pub fn resolve_spawn_z(&self, map_id: u8, x: u16, y: u16, fallback_z: i8) -> i8 {
        let Some(column) = self.query_tile(map_id, i32::from(x), i32::from(y)) else {
            return fallback_z;
        };

        let effective_fallback = self
            .infer_placeholder_ground_z(
                map_id,
                i32::from(x),
                i32::from(y),
                &column,
                fallback_z,
                None,
            )
            .unwrap_or(fallback_z);
        let surfaces = Self::collect_spawn_surfaces(&column, effective_fallback);
        if surfaces.is_empty() {
            let safe_z = if column.land.is_placeholder() {
                effective_fallback
            } else {
                column.land.z
            };
            warn!(
                "⚠️ 出生座標 ({}, {}, map={}) 無可站立表面，安全回退 Z={}",
                x, y, map_id, safe_z
            );
            return safe_z;
        }

        let fb = i32::from(effective_fallback);
        surfaces
            .into_iter()
            .min_by_key(|&sz| ((i32::from(sz) - fb).abs(), sz))
            .unwrap_or(effective_fallback)
    }

    /// 若來源格點正站立於具高度之靜態階梯／可站立表面頂端，推導其可踏表面基準高度，
    /// 供步回全零佔位空地時還原地面高度（避免下階後仍漂浮於階梯頂高）。
    ///
    /// 橋樑／碼頭木板（`BRIDGE`）的 `item.z` 是板底緣，底緣以下通常是水面或空洞，
    /// 直接採用會把走下木板的實體壓入板底；此類表面改以可踏頂面（`top_z`）為參考高度。
    /// 純水平樓板／階梯（無 `BRIDGE`）仍採底緣 `item.z`，代表其坐落的地面基準。
    fn standing_static_base_z(column: &TileColumn, standing_z: i8) -> Option<i8> {
        let base_z = column
            .statics
            .iter()
            .filter_map(|item| {
                let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
                let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
                let is_impassable = (item.flags & tile_flags::IMPASSABLE) != 0;
                if !is_surface || is_impassable || item.height == 0 {
                    return None;
                }
                let step_offset = if is_bridge {
                    i32::from(item.height) / 2
                } else {
                    i32::from(item.height)
                };
                let top_z = (i32::from(item.z) + step_offset)
                    .clamp(i32::from(i8::MIN), i32::from(i8::MAX))
                    as i8;
                (top_z == standing_z).then_some(if is_bridge { top_z } else { item.z })
            })
            .min()?;

        // 排除疊層樓梯柱（下方仍有其他可站立表面），維持樓梯頂端高度而非降回中間墊磚底緣。
        // 比較各表面的可踏頂面高度：橋板自身底緣低於其頂面，不得被誤判為「下方的表面」。
        let has_surface_below = column.statics.iter().any(|item| {
            let is_bridge = (item.flags & tile_flags::BRIDGE) != 0;
            if (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) == 0
                || (item.flags & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                    != 0
            {
                return false;
            }
            let step_offset = if is_bridge {
                i32::from(item.height) / 2
            } else {
                i32::from(item.height)
            };
            i32::from(item.z) + step_offset < i32::from(base_z)
        });
        if has_surface_below {
            None
        } else {
            Some(base_z)
        }
    }

    /// 檢查從 `(from_x, from_y, from_z)` 單步移動至 `(to_x, to_y)` 是否合法，並回傳落點 Z 高度
    #[allow(clippy::too_many_arguments)]
    pub fn can_move_step(
        &self,
        map_id: u8,
        from_x: i32,
        from_y: i32,
        from_z: i8,
        to_x: i32,
        to_y: i32,
    ) -> Option<MoveStepResolution> {
        self.can_move_step_for_body(
            map_id,
            from_x,
            from_y,
            from_z,
            to_x,
            to_y,
            MoveBody::PLAYER,
        )
    }

    /// 依生物體型（淨空高度與步高上限）檢查單步移動是否合法。
    ///
    /// [`MoveBody::PLAYER`] 與 [`Self::can_move_step`] 行為完全一致；小型動物以較矮淨空
    /// 與較低步高判定，不得攀爬人類可跨越的坡緣或矮牆。
    #[allow(clippy::too_many_arguments)]
    pub fn can_move_step_for_body(
        &self,
        map_id: u8,
        from_x: i32,
        from_y: i32,
        from_z: i8,
        to_x: i32,
        to_y: i32,
        body: MoveBody,
    ) -> Option<MoveStepResolution> {
        let Some(target_col) = self.query_tile(map_id, to_x, to_y) else {
            // 區塊缺失／損毀時無地表與靜態物資料可驗證，一律拒絕步進；
            // 禁止以 2D 方式放行（否則可穿過懸崖、岩壁與靜態物）。
            warn!(
                "⚠️ 地圖 {} ({}, {}) 區塊資料缺失，步進拒絕",
                map_id, to_x, to_y
            );
            return None;
        };
        let base_land_hint_z = if target_col.land.is_placeholder() {
            self.query_tile(map_id, from_x, from_y)
                .and_then(|from_col| Self::standing_static_base_z(&from_col, from_z))
                .unwrap_or(from_z)
        } else {
            from_z
        };
        // 佔位地表格點若自身 Land Z 高於由鄰格結構推導的地面，且該格具備陸側乾燥證據
        // （1 格內同層乾燥鄰格／貼地建築）並有足夠淨空，視為岸上石板／泥土地面，採用自身
        // Land Z。這讓碼頭木板 (1485,1745,z=-2) 能自然跨上北側石板地 z=0，也讓荒野海岸的
        // 獨立棧橋踏上乾燥泥土地；無陸側證據的海面空格（如 Britain 碼頭外側 x=1437,y=1753）
        // 仍不得被抬成可站立地面。建築證據一律經 `placeholder_has_ground_building` 的高度
        // 界線過濾，避免二樓屋簷把外海空白格背書成岸帶。
        let land_lift_z = if target_col.land.is_placeholder()
            && Self::surface_within_step_range_for_body(
                i32::from(from_z),
                target_col.land.z,
                body,
            )
            && !Self::surface_blocks_column_for_height(
                &target_col,
                i32::from(target_col.land.z),
                None,
                body.height,
            )
            && (Self::column_has_ground_building(&target_col, target_col.land.z)
                || self.placeholder_touches_dry_land(
                    map_id,
                    to_x,
                    to_y,
                    &target_col,
                    target_col.land.z,
                ))
        {
            Some(target_col.land.z)
        } else {
            None
        };
        let target_land_hint_z = match self.infer_placeholder_ground_z(
            map_id,
            to_x,
            to_y,
            &target_col,
            base_land_hint_z,
            None,
        ) {
            Some(inferred) => land_lift_z.filter(|&lift| lift > inferred).unwrap_or(inferred),
            None => land_lift_z
                .filter(|&lift| lift > base_land_hint_z)
                .unwrap_or(base_land_hint_z),
        };
        let new_z = Self::pick_reachable_surface_for_body(
            &target_col,
            from_z,
            target_land_hint_z,
            body,
        )?;
        let new_z =
            self.clamp_unsupported_placeholder_fall(map_id, to_x, to_y, &target_col, from_z, new_z);
        // 佔位格若缺乏明確 Surface 支撐（純水域／水面上空／碼頭岸壁地底／開放海域缺口），
        // 三關卡一律不可站上：此處與 `is_land_standable_at`／`is_spawn_tile_clear` 共用
        // 同一份 `placeholder_land_support_missing` 判準，且不再有「移動端寬鬆」的分支——
        // 只要能走上該格，站立／生成驗證就必然認可同一格，反之亦然（R1/R6）。
        if self.placeholder_land_support_missing(map_id, to_x, to_y, &target_col, new_z) {
            return None;
        }

        let dx = to_x - from_x;
        let dy = to_y - from_y;
        // 對角線移動：檢查兩側正交鄰格是否皆可通過，防止斜角穿牆；
        // 並限制兩側表面與落點的高差，避免沿 45° 陡崖角落逐格斜向攀爬。
        if dx.abs() == 1 && dy.abs() == 1 {
            for (sx, sy) in [(to_x, from_y), (from_x, to_y)] {
                match self.query_tile(map_id, sx, sy) {
                    Some(side) => {
                        let side_z =
                            Self::pick_reachable_surface_for_body(&side, from_z, base_land_hint_z, body)?;
                        if (i32::from(side_z) - i32::from(new_z)).abs()
                            > MAX_DIAGONAL_CORNER_STEP_Z
                        {
                            return None;
                        }
                    }
                    // 側格缺塊時無法驗證淨空，對角步進一律拒絕（含越界側格）
                    None => return None,
                }
            }
        }

        Some(MoveStepResolution { new_z })
    }

    /// 彙整指定格點上的動態世界物件，判斷是否於站立高度 `standing_z` 阻擋角色。
    pub fn dynamic_obstacles_block(
        obstacles: &[DynamicObstacle],
        map_id: u8,
        x: i32,
        y: i32,
        standing_z: i8,
    ) -> bool {
        let standing_z = i32::from(standing_z);
        obstacles
            .iter()
            .any(|item| item.map_id == map_id && item.x == x && item.y == y && item.blocks_at(standing_z))
    }

    /// 與 [`Self::can_move_step`] 相同，但額外彙整目標格與斜向兩側正交格的動態世界物件
    /// （`World Items`，含門扇）進行 16 單位身高淨空與開門狀態判定。
    #[allow(clippy::too_many_arguments)]
    pub fn can_move_step_with_obstacles(
        &self,
        map_id: u8,
        from_x: i32,
        from_y: i32,
        from_z: i8,
        to_x: i32,
        to_y: i32,
        obstacles: &[DynamicObstacle],
    ) -> Option<MoveStepResolution> {
        let resolution = self.can_move_step(map_id, from_x, from_y, from_z, to_x, to_y)?;

        // 目標格：以實際落點 Z 檢查動態物件垂直區間。
        if Self::dynamic_obstacles_block(obstacles, map_id, to_x, to_y, resolution.new_z) {
            return None;
        }

        // 斜向移動：兩側正交格也不得被動態障礙（含關閉的門扇）封死。
        let dx = to_x - from_x;
        let dy = to_y - from_y;
        if dx.abs() == 1 && dy.abs() == 1 {
            for (sx, sy) in [(to_x, from_y), (from_x, to_y)] {
                if Self::dynamic_obstacles_block(obstacles, map_id, sx, sy, from_z) {
                    return None;
                }
            }
        }

        Some(resolution)
    }

    /// 無鎖查詢物品圖形（`item_id`）的 TileData 碰撞資訊 `(flags, height)`。
    ///
    /// 未載入 TileData（純記憶體測試地形）時回傳 `None`，呼叫端應退回既有靜態／門扇判定。
    pub fn item_collision_trait(&self, item_id: u16) -> Option<(u64, u8)> {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx { tile_data, .. }) => {
                tile_data.as_ref().map(|table| table.item_trait(item_id))
            }
            _ => None,
        }
    }

    /// 檢查水生／兩棲生物從 `(from_x, from_y, from_z)` 單步游動至 `(to_x, to_y)` 是否合法，並回傳水面 Z 高度
    pub fn can_swim_step(
        &self,
        map_id: u8,
        from_x: i32,
        from_y: i32,
        from_z: i8,
        to_x: i32,
        to_y: i32,
    ) -> Option<MoveStepResolution> {
        let pick_water = |col: &TileColumn| -> Option<i8> {
            let cur = i32::from(from_z);
            let surfaces = Self::resolve_water_surfaces(col);
            if !surfaces.is_empty() {
                return surfaces
                    .into_iter()
                    .filter(|&sz| (i32::from(sz) - cur).abs() <= MAX_STEP_UP)
                    .min_by_key(|&sz| ((i32::from(sz) - cur).abs(), sz));
            }
            if col.land.is_placeholder() && from_z < 0 && !Self::placeholder_water_blocked(col, cur)
            {
                return Some(from_z);
            }
            None
        };

        let target_col = self.query_tile(map_id, to_x, to_y)?;
        let new_z = pick_water(&target_col)?;

        let dx = to_x - from_x;
        let dy = to_y - from_y;
        // 對角線游動：兩側正交鄰格也須具備可游動水面，避免斜穿岸角或礁岩
        if dx.abs() == 1 && dy.abs() == 1 {
            for (sx, sy) in [(to_x, from_y), (from_x, to_y)] {
                let side = self.query_tile(map_id, sx, sy)?;
                pick_water(&side)?;
            }
        }

        Some(MoveStepResolution { new_z })
    }

    /// 當移動受阻並準備發送 `0x21 MovementReject` 回彈時，校正回彈點 `(cur_x, cur_y)` 的 Z 高度。
    ///
    /// 在 `world-map.rpx` 佔位地表區域，若玩家原本沿空地移動時伺服器端 `cur_z` 仍停留在低處（例如 `0`），
    /// 而相鄰建築牆基實際位於較高地面（例如 `z = 15`），直接以 `z = 0` 回彈會將 ClassicUO 客戶端壓入地下
    /// 導致無法繼續步進。此處於回彈格為無靜態表面的佔位地表時，參考阻擋格與鄰格貼地結構物底緣高度進行校正。
    pub fn resolve_reject_z(
        &self,
        map_id: u8,
        cur_x: i32,
        cur_y: i32,
        cur_z: i8,
        blocked_x: i32,
        blocked_y: i32,
    ) -> i8 {
        let Some(cur_col) = self.query_tile(map_id, cur_x, cur_y) else {
            return cur_z;
        };
        // 在佔位空地（無低處結構靜態物）撞擊坐落於高台地的實心承重牆（如 B 城 z=20 城牆）時，
        // 若伺服器端 cur_z 低於牆基高度，直接對齊至牆基高度回彈，避免 0x21 將 ClassicUO 客戶端壓入地下卡死。
        // （門框上方過梁如 (1471, 1695) height=3 不會命中 lowest_grounded_wall_z，絕不誤彈至屋頂。）
        // 真實 land 上線後（佔位格已近乎為 0），同一情境改以「實地高度」為牆基參照：
        // 城牆／門檻坐落於 z=10、z=20 等真實地面時，仍須把回彈點對齊到牆基，
        // 否則會退回 cur_z=0（等於讓 NPC／玩家在地面下通過門洞）。
        // 為避免誤彈至屋頂，非佔位格額外要求牆基與實地高度相差 <= 5。
        let ground_ref = if cur_col.land.is_placeholder() {
            None
        } else {
            Some(
                self.try_resolve_spawn_z(map_id, cur_x as u16, cur_y as u16, cur_col.land.z)
                    .unwrap_or(cur_col.land.z),
            )
        };
        let wall_sits_on_ground = match ground_ref {
            None => true,
            Some(gz) => {
                self.query_tile(map_id, blocked_x, blocked_y)
                    .and_then(|c| Self::lowest_grounded_wall_z(&c))
                    .is_some_and(|wz| (i32::from(wz) - i32::from(gz)).abs() <= 5)
            }
        };
        if wall_sits_on_ground
            && !Self::land_blocks_walking(&cur_col.land)
            && let Some(blocked_col) = self.query_tile(map_id, blocked_x, blocked_y)
            && let Some(wall_z) = Self::lowest_grounded_wall_z(&blocked_col)
            && i32::from(cur_z) < i32::from(wall_z)
        {
            let has_low_static = cur_col.statics.iter().any(|item| {
                (item.flags
                    & (tile_flags::SURFACE
                        | tile_flags::BRIDGE
                        | tile_flags::WALL
                        | tile_flags::IMPASSABLE))
                    != 0
                    && i32::from(item.z) < i32::from(wall_z) + PLAYER_HEIGHT
            });
            if !has_low_static && !Self::surface_blocks_column(&cur_col, i32::from(wall_z), None) {
                return wall_z;
            }
        }
        let resolved = self
            .infer_placeholder_ground_z(
                map_id,
                cur_x,
                cur_y,
                &cur_col,
                cur_z,
                Some((blocked_x, blocked_y)),
            )
            .unwrap_or(cur_z);
        // 回彈校正僅允許貼近地基／台階高度，嚴禁把位於門前地面的玩家（cur_z < 10）
        // 因為門框／屋簷底緣位於二樓高度（>= 18）而瞬間彈射到屋頂。
        if i32::from(cur_z) < 10 && i32::from(resolved) >= 18 {
            cur_z
        } else {
            resolved
        }
    }

    /// 判斷格點是否包含坐落於真實高台地面的實心承重牆（排除門楣／垛口與上方已有底層地板的二樓牆體），
    /// 若存在則回傳最低牆基高度。
    fn lowest_grounded_wall_z(column: &TileColumn) -> Option<i8> {
        let lowest_wall_z = column
            .statics
            .iter()
            .filter(|item| {
                (item.flags & tile_flags::WALL) != 0
                    && (item.flags & tile_flags::IMPASSABLE) != 0
                    && i32::from(item.height) >= PLAYER_HEIGHT
                    && item.z >= 0
                    && i32::from(item.z) <= GROUNDED_WALL_MAX_BASE_Z
            })
            .map(|item| item.z)
            .min()?;

        let has_floor_below = column.statics.iter().any(|item| {
            (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0
                && (item.flags & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                    == 0
                && item.z >= 0
                && item.z < lowest_wall_z
        });
        if has_floor_below {
            None
        } else {
            Some(lowest_wall_z)
        }
    }

    /// 取得單一格點中非屋頂結構靜態物件的基準高度（依 `base_z` 過濾地下室負高度，防止地表角色被地下室結構遮蔽或下吸）
    fn anchored_static_z_for_base(column: &TileColumn, base_z: i8) -> Option<i8> {
        let structural = column.statics.iter().filter(|item| {
            (item.flags & tile_flags::ROOF) == 0
                && (item.flags
                    & (tile_flags::WALL
                        | tile_flags::IMPASSABLE
                        | tile_flags::SURFACE
                        | tile_flags::BRIDGE))
                    != 0
        });
        if base_z >= 0 {
            structural
                .filter(|item| item.z >= 0)
                .map(|item| item.z)
                .min()
        } else {
            structural
                .map(|item| item.z)
                .min_by_key(|&z| ((i32::from(z) - i32::from(base_z)).abs(), z))
        }
    }

    /// 推導佔位地表格點 `(x, y)` 在鄰近貼地結構物上的參考地面高度。
    ///
    /// 僅適用於 `column.land.is_placeholder()` 且該格本身不含可站立表面或牆體／阻擋靜態物件的情境；
    /// 候選高度須落於 `base_z` 的單步可達範圍內且於 `column` 上具備足夠玩家身高淨空。
    fn infer_placeholder_ground_z(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        base_z: i8,
        preferred_neighbor: Option<(i32, i32)>,
    ) -> Option<i8> {
        if !column.land.is_placeholder() || Self::land_blocks_walking(&column.land) {
            return None;
        }
        let has_structural_static = column.statics.iter().any(|item| {
            (item.flags
                & (tile_flags::SURFACE
                    | tile_flags::BRIDGE
                    | tile_flags::WALL
                    | tile_flags::IMPASSABLE))
                != 0
        });
        if has_structural_static {
            return None;
        }

        let is_valid_candidate = |cand_z: i8| -> bool {
            // 禁止將地面層以上（base_z >= 0）的角色藉由鄰近地下室地板／牆基（cand_z < 0）往下拉入地下室
            if base_z >= 0 && cand_z < 0 {
                return false;
            }
            // 禁止將地面高度（< 18）的角色／NPC 藉由鄰近二樓牆楣、拱門或屋簷（>= 18）拉升至屋頂／城樓
            if i32::from(base_z) < 18 && i32::from(cand_z) >= 18 {
                return false;
            }
            // 當角色已具備非零高度時，不得因鄰格高層樓板（如城樓 z=40）而向上拉升超過單階高度
            if base_z != 0 && i32::from(cand_z) > i32::from(base_z) + MAX_STATIC_SURFACE_STEP_UP {
                return false;
            }
            Self::surface_within_step_range(i32::from(base_z), cand_z)
                && !Self::surface_blocks_column(column, i32::from(cand_z), None)
        };

        if let Some((nx, ny)) = preferred_neighbor
            && let Some(neighbor_col) = self.query_tile(map_id, nx, ny)
            && let Some(cand_z) = Self::anchored_static_z_for_base(&neighbor_col, base_z)
            && is_valid_candidate(cand_z)
        {
            return (cand_z != base_z).then_some(cand_z);
        }

        let mut best: Option<i8> = None;
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let Some(neighbor_col) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                let Some(cand_z) = Self::anchored_static_z_for_base(&neighbor_col, base_z) else {
                    continue;
                };
                if !is_valid_candidate(cand_z) {
                    continue;
                }
                // 當呼叫端已明確指定非零高度（如室內／二樓 NPC）時，
                // 僅接受與 base_z 差值在單步攀升內且最接近 base_z 的鄰格高度，
                // 避免被鄰近牆底 z=0 往下拉沉至地底。
                if base_z != 0 && (i32::from(cand_z) - i32::from(base_z)).abs() > MAX_STEP_UP {
                    continue;
                }
                best = Some(match best {
                    Some(prev) if base_z != 0 => {
                        let prev_diff = (i32::from(prev) - i32::from(base_z)).abs();
                        let cand_diff = (i32::from(cand_z) - i32::from(base_z)).abs();
                        if cand_diff < prev_diff { cand_z } else { prev }
                    }
                    Some(prev) => prev.min(cand_z),
                    None => cand_z,
                });
            }
        }

        best.filter(|&z| z != base_z)
    }

    /// 依生物體型挑選可由 `from_z` 單步抵達的表面高度。
    fn pick_reachable_surface_for_body(
        column: &TileColumn,
        from_z: i8,
        land_hint_z: i8,
        body: MoveBody,
    ) -> Option<i8> {
        let entries =
            Self::resolve_walkable_surface_entries_for_height(column, land_hint_z, body.height);
        let cur = i32::from(from_z);
        if let Some(reachable) = entries
            .iter()
            .copied()
            .filter(|&surface| {
                Self::surface_within_step_range_for_surface(cur, surface, body)
            })
            // 禁止由上方樓板／斜坡穿透被覆蓋的深層 Land Z（洞穴底、地下室底層）
            .filter(|&surface| !Self::land_floor_is_covered_below(column, surface, cur, body))
            .min_by_key(|&surface| ((i32::from(surface.z) - cur).abs(), surface.z))
        {
            return Some(reachable.z);
        }

        let surfaces: Vec<i8> = entries.into_iter().map(|s| s.z).collect();
        Self::resolve_ground_below_overhead_floors(column, cur, land_hint_z, &surfaces, body)
    }

    /// 判斷候選 Land 地表是否為「上方已有可站立 Static 樓板覆蓋」的下層地面。
    ///
    /// 此情境代表該 Land Z 屬於被樓板封住的洞穴／地下室底層，角色不得由上方直接
    /// 穿透 Surface 墜入（避免落地後爬升高度差 > `MAX_STEP_UP` 而永久卡死）。
    /// 角色本來就位於下層（`cur <= 地表高度`）時不受限制；
    /// 位於頭頂淨空上方（角色未曾站於其上且無法單步觸及）的高層樓板亦不計為阻擋覆蓋。
    fn land_floor_is_covered_below(
        column: &TileColumn,
        surface: WalkableSurface,
        cur: i32,
        body: MoveBody,
    ) -> bool {
        if !surface.is_land {
            return false;
        }
        let cz = i32::from(surface.z);
        if cz >= cur {
            return false;
        }
        column.statics.iter().any(|item| {
            let is_surface = (item.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0;
            let is_blocked = (item.flags
                & (tile_flags::IMPASSABLE | tile_flags::ROOF | tile_flags::FOLIAGE))
                != 0;
            if !is_surface || is_blocked {
                return false;
            }
            let step_offset = if (item.flags & tile_flags::BRIDGE) != 0 {
                i32::from(item.height) / 2
            } else {
                i32::from(item.height)
            };
            let cover_z = i32::from(item.z) + step_offset;
            cover_z > cz
                && i32::from(item.z) < cur + body.height
                && cover_z <= cur + body.max_step_up
        })
    }

    /// 佔位地表（無真實 Land Z）上，若落點較目前高度「大幅」下墜且目標格與鄰格皆無
    /// Static 地板支撐，視為無底深坑／未知地勢；保留來源高度，避免伺服器把角色壓入
    /// 客戶端真實地表以下而鎖死。小幅度下階（階梯、碼頭木板）不受影響。
    fn clamp_unsupported_placeholder_fall(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        column: &TileColumn,
        from_z: i8,
        new_z: i8,
    ) -> i8 {
        if !column.land.is_placeholder()
            || new_z >= from_z
            || i32::from(from_z) - i32::from(new_z) <= MAX_STATIC_SURFACE_STEP_DOWN
            || Self::column_has_explicit_surface_at(column, i32::from(new_z))
        {
            return new_z;
        }
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let Some(neighbor) = self.query_tile(map_id, x + dx, y + dy) else {
                    continue;
                };
                let supported = Self::column_has_explicit_surface_at(&neighbor, i32::from(new_z))
                    || (!neighbor.land.is_placeholder()
                        && i32::from(neighbor.land.z) == i32::from(new_z));
                if supported {
                    return new_z;
                }
            }
        }
        from_z
    }

    /// 判斷目標表面高度是否落在單步可攀升／可落下範圍內
    #[inline]
    fn surface_within_step_range(cur: i32, surface_z: i8) -> bool {
        let s = i32::from(surface_z);
        s <= cur + MAX_STEP_UP && cur - s <= MAX_STEP_DOWN
    }

    /// 依表面類型判斷單步可攀升／可落下範圍（真實 Land／橋樑斜坡與純水平樓板各有限制，
    /// 並受生物體型步高上限約束）
    #[inline]
    fn surface_within_step_range_for_surface(
        cur: i32,
        surface: WalkableSurface,
        body: MoveBody,
    ) -> bool {
        let s = i32::from(surface.z);
        let max_up = surface.max_step_up.min(body.max_step_up);
        let max_down = surface.max_step_down.min(body.max_step_down);
        s <= cur + max_up && cur - s <= max_down
    }

    /// 以生物體型步高上限判斷目標表面高度是否落在單步可攀升／可落下範圍內
    #[inline]
    fn surface_within_step_range_for_body(cur: i32, surface_z: i8, body: MoveBody) -> bool {
        let s = i32::from(surface_z);
        s <= cur + body.max_step_up && cur - s <= body.max_step_down
    }

    /// 佔位地表上的樓板／牆面走道（非橋樑斜坡）若全部高於單步可攀升高度，
    /// 代表角色實際行走在這些地板「下方」的地面（例如城牆缺口、牆底通道、建物內側）。
    /// 此時若只保留牆頂表面，會因永遠爬不上去而讓地面移動全部被拒絕（卡死在原地），
    /// 因此回退到由來源格推導的地面高度 `land_hint_z`；地面仍被牆基等阻擋時維持不可通行。
    fn resolve_ground_below_overhead_floors(
        column: &TileColumn,
        cur: i32,
        land_hint_z: i8,
        surfaces: &[i8],
        body: MoveBody,
    ) -> Option<i8> {
        if surfaces.is_empty()
            || !column.land.is_placeholder()
            || Self::land_blocks_walking(&column.land)
        {
            return None;
        }
        // 僅處理「地板在頭頂」的情境；表面在腳下過深處時不憑空鋪地面，避免懸空行走
        if !surfaces
            .iter()
            .all(|&sz| i32::from(sz) > cur + body.max_step_up)
        {
            return None;
        }
        // 橋樑／階梯斜坡若起點位於頭頂上方（完全高於人物淨空），下方仍可通行地面；
        // 若同格存在低矮／貼地橋階，則禁止從下方穿過，避免掉回橋底或繞過攀升限制。
        let has_low_bridge = column.statics.iter().any(|item| {
            (item.flags & tile_flags::BRIDGE) != 0
                && (item.flags & tile_flags::IMPASSABLE) == 0
                && i32::from(item.z) < cur + body.height
        });
        let has_walkable_floor = !has_low_bridge
            && column.statics.iter().any(|item| {
                (item.flags & tile_flags::SURFACE) != 0
                    && (item.flags & tile_flags::IMPASSABLE) == 0
                    && ((item.flags & tile_flags::BRIDGE) == 0
                        || i32::from(item.z) >= cur + body.height)
            });
        if !has_walkable_floor || !Self::surface_within_step_range_for_body(cur, land_hint_z, body) {
            return None;
        }
        if Self::surface_blocks_column_for_height(column, i32::from(land_hint_z), None, body.height)
        {
            return None;
        }
        Some(land_hint_z)
    }

    /// 載入世界地圖
    pub fn load_world_map<P: AsRef<Path>>(&self, path: P) -> AssetResult<Arc<WorldMap>> {
        let path = path.as_ref().to_path_buf();

        // 檢查緩存
        if let Some(item) = self.get_cached_item(&path) {
            if let CacheItem::WorldMap(world_map) = item {
                return Ok(world_map);
            } else {
                return Err(AssetError::TypeMismatch(format!(
                    "資源 {:?} 不是世界地圖",
                    path
                )));
            }
        }

        // 載入世界地圖
        info!("載入世界地圖: {:?}", path);
        let reader = WorldMapReader::open(&path)?;

        // 嘗試載入鏈接表
        let link_table_path = path.with_extension("map.idx");
        let link_table = if link_table_path.exists() {
            match MapLinkTable::load(&link_table_path) {
                Ok(table) => {
                    info!("成功載入地圖鏈接表: {:?}", link_table_path);
                    Some(table)
                }
                Err(err) => {
                    error!("載入地圖鏈接表失敗: {}", err);
                    None
                }
            }
        } else {
            debug!("地圖鏈接表不存在: {:?}", link_table_path);
            None
        };

        // 創建世界地圖資源
        let world_map = Arc::new(WorldMap::try_new(reader, link_table)?);

        // 添加到緩存
        self.cache_item(path, CacheItem::WorldMap(Arc::clone(&world_map)));

        Ok(world_map)
    }

    /// 載入生物註冊表
    pub fn load_mob_registry<P: AsRef<Path>>(&self, path: P) -> AssetResult<Arc<MobRegistry>> {
        let path = path.as_ref().to_path_buf();

        // 檢查緩存
        if let Some(item) = self.get_cached_item(&path) {
            if let CacheItem::MobRegistry(mob_registry) = item {
                return Ok(mob_registry);
            } else {
                return Err(AssetError::TypeMismatch(format!(
                    "資源 {:?} 不是生物註冊表",
                    path
                )));
            }
        }

        // 載入生物註冊表
        info!("載入生物註冊表: {:?}", path);
        let reader = RpxReader::open(&path)?;

        // 檢查資源類型
        if reader.resource_type() != ResourceType::MobRegistry {
            return Err(AssetError::TypeMismatch(format!(
                "資源 {:?} 不是生物註冊表",
                path
            )));
        }

        // 嘗試載入 ID 鏈接表
        let link_table_path = path.with_extension("id_revert.bin");
        let link_table = if link_table_path.exists() {
            match IdLinkTable::load(&link_table_path) {
                Ok(table) => {
                    info!("成功載入 ID 鏈接表: {:?}", link_table_path);
                    Some(table)
                }
                Err(err) => {
                    error!("載入 ID 鏈接表失敗: {}", err);
                    None
                }
            }
        } else {
            debug!("ID 鏈接表不存在: {:?}", link_table_path);
            None
        };

        // 創建生物註冊表資源
        let mob_registry = Arc::new(MobRegistry::new(reader, link_table));

        // 添加到緩存
        self.cache_item(path, CacheItem::MobRegistry(Arc::clone(&mob_registry)));

        Ok(mob_registry)
    }

    /// 載入物理特徵
    pub fn load_physics_traits<P: AsRef<Path>>(&self, path: P) -> AssetResult<Arc<PhysicsTraits>> {
        let path = path.as_ref().to_path_buf();

        // 檢查緩存
        if let Some(item) = self.get_cached_item(&path) {
            if let CacheItem::PhysicsTraits(physics_traits) = item {
                return Ok(physics_traits);
            } else {
                return Err(AssetError::TypeMismatch(format!(
                    "資源 {:?} 不是物理特徵",
                    path
                )));
            }
        }

        // 載入物理特徵
        info!("載入物理特徵: {:?}", path);
        let reader = RpxReader::open(&path)?;

        // 檢查資源類型
        if reader.resource_type() != ResourceType::PhysicsTraits {
            return Err(AssetError::TypeMismatch(format!(
                "資源 {:?} 不是物理特徵",
                path
            )));
        }

        // 創建物理特徵資源
        let physics_traits = Arc::new(PhysicsTraits::new(reader));

        // 添加到緩存
        self.cache_item(path, CacheItem::PhysicsTraits(Arc::clone(&physics_traits)));

        Ok(physics_traits)
    }

    /// 載入字串表
    pub fn load_string_table<P: AsRef<Path>>(&self, path: P) -> AssetResult<Arc<StringTable>> {
        let path = path.as_ref().to_path_buf();

        // 檢查緩存
        if let Some(item) = self.get_cached_item(&path) {
            if let CacheItem::StringTable(string_table) = item {
                return Ok(string_table);
            } else {
                return Err(AssetError::TypeMismatch(format!(
                    "資源 {:?} 不是字串表",
                    path
                )));
            }
        }

        // 載入字串表
        info!("載入字串表: {:?}", path);
        let reader = RpxReader::open(&path)?;

        // 檢查資源類型
        if reader.resource_type() != ResourceType::StringTable {
            return Err(AssetError::TypeMismatch(format!(
                "資源 {:?} 不是字串表",
                path
            )));
        }

        // 創建字串表資源
        let string_table = Arc::new(StringTable::new(reader));

        // 添加到緩存
        self.cache_item(path, CacheItem::StringTable(Arc::clone(&string_table)));

        Ok(string_table)
    }

    fn lock_cache(&self) -> MutexGuard<'_, HashMap<PathBuf, CacheItem>> {
        match self.cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("⚠️ 資源快取鎖曾發生中毒，已安全恢復存取");
                poisoned.into_inner()
            }
        }
    }

    /// 從緩存中獲取資源
    fn get_cached_item(&self, path: &Path) -> Option<CacheItem> {
        let cache = self.lock_cache();
        if let Some(item) = cache.get(path) {
            match item {
                CacheItem::WorldMap(world_map) => Some(CacheItem::WorldMap(Arc::clone(world_map))),
                CacheItem::MobRegistry(mob_registry) => {
                    Some(CacheItem::MobRegistry(Arc::clone(mob_registry)))
                }
                CacheItem::PhysicsTraits(physics_traits) => {
                    Some(CacheItem::PhysicsTraits(Arc::clone(physics_traits)))
                }
                CacheItem::StringTable(string_table) => {
                    Some(CacheItem::StringTable(Arc::clone(string_table)))
                }
            }
        } else {
            None
        }
    }

    /// 將資源添加到緩存
    fn cache_item(&self, path: PathBuf, item: CacheItem) {
        let mut cache = self.lock_cache();
        cache.insert(path, item);
    }

    /// 清除緩存（含世界地圖解壓 chunk LRU 快取）
    pub fn clear_cache(&self) {
        let mut cache = self.lock_cache();
        cache.clear();
        if let Some(TerrainWorld::Rpx { world_map, .. }) = &self.terrain_world {
            world_map.clear_chunk_cache();
        }
        info!("資源緩存已清除");
    }

    /// 取得主世界地圖解壓 chunk LRU 快取目前的項目數
    pub fn terrain_chunk_cache_len(&self) -> usize {
        match &self.terrain_world {
            Some(TerrainWorld::Rpx { world_map, .. }) => world_map.chunk_cache_len(),
            _ => 0,
        }
    }

    /// 從緩存中移除指定資源
    pub fn remove_from_cache<P: AsRef<Path>>(&self, path: P) {
        let path = path.as_ref();
        let mut cache = self.lock_cache();
        if cache.remove(path).is_some() {
            info!("已從緩存中移除資源: {:?}", path);
        }
    }

    /// 獲取緩存中的資源數量
    pub fn cache_size(&self) -> usize {
        let cache = self.lock_cache();
        cache.len()
    }
}

impl Default for AssetManager {
    fn default() -> Self {
        Self::new()
    }
}

/// 受控全域資產槽（供 Rhai 唯讀地形查詢，僅暴露只讀 `Arc<AssetManager>`）
static SCRIPT_ASSETS: std::sync::RwLock<Option<Arc<AssetManager>>> = std::sync::RwLock::new(None);

/// 設定腳本唯讀查詢使用之 `AssetManager`
pub fn set_script_assets(assets: Arc<AssetManager>) {
    match SCRIPT_ASSETS.write() {
        Ok(mut g) => *g = Some(assets),
        Err(p) => *p.into_inner() = Some(assets),
    }
}

/// 取得腳本唯讀查詢使用之 `AssetManager`
pub fn script_assets() -> Option<Arc<AssetManager>> {
    match SCRIPT_ASSETS.read() {
        Ok(g) => g.clone(),
        Err(p) => p.into_inner().clone(),
    }
}

/// 清除腳本唯讀查詢使用之全域 `AssetManager`（僅測試隔離用）
pub fn clear_script_assets() {
    match SCRIPT_ASSETS.write() {
        Ok(mut g) => *g = None,
        Err(p) => *p.into_inner() = None,
    }
}

/// 僅測試用全域鎖：凡 set／讀取斷言／clear `SCRIPT_ASSETS` 者必須先持鎖；生產程式碼嚴禁使用。
pub static SCRIPT_ASSETS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn wall_cap_surface_never_walkable_and_blocks_all_cz() {
        // P1/P4：帶 SURFACE 的牆帽（WALL｜IMPASSABLE）不得成為可踏表面，
        // 且於任何腳底高度（不限 cz == 0）與身體區間重疊即阻擋，
        // 防止老鼠等小型生物沿低矮牆帽（z > 0）逐階往上爬。
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        // (11, 10)：牆帽 z=8..12
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0004,
                    z: 8,
                    height: 4,
                    hue: 0,
                    flags: tile_flags::SURFACE | tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);

        // 貼地（cz == 0）不得踏上牆帽格
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 10).is_none(),
            "貼地不得踏上牆帽格"
        );
        // 高處（cz > 0，如回聲高度 10）身體與牆帽重疊同樣不得踏上
        assert!(
            assets.can_move_step(0, 10, 10, 10, 11, 10).is_none(),
            "高處身體與牆帽重疊同樣不得踏上"
        );
        // 牆帽格自身解析不出任何可站立出生表面
        assert_eq!(
            assets.try_resolve_spawn_z(0, 11, 10, 8),
            None,
            "牆帽格不得解析出可站立出生表面"
        );
    }

    #[test]
    fn high_roof_eave_surface_is_not_walkable() {
        // P1：高處屋簷／壓簷（帶 ROOF 的 SURFACE 片）不得成為可踏表面；
        // 出生解析應落至其下方地表，而非屋簷頂面。
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x1495,
                    z: 18,
                    height: 3,
                    hue: 0,
                    flags: tile_flags::SURFACE | tile_flags::ROOF | tile_flags::IMPASSABLE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);

        assert!(
            assets.can_move_step(0, 10, 10, 18, 11, 10).is_none(),
            "屋簷格不得被踏上（即使來源高度與屋簷同層）"
        );
        // 出生請求高度懸浮於屋簷下方（z=10）時，解析應退回下方地表而非屋簷
        assert_eq!(
            assets.try_resolve_spawn_z(0, 11, 10, 10),
            Some(0),
            "屋簷下的出生高度應落至地表"
        );
    }

    #[test]
    fn spawn_z_prefers_neighbor_static_floor_over_placeholder_echo() {
        // P2：佔位格自身無本地可走表面時，出生 Z 優先參考鄰近合法靜態地板高度，
        // 不再直接回聲 fallback_z（尤其 z=0）把 NPC 壓進真實鋪面之下。
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        // (10, 10)：純佔位空格（無任何靜態）；(11, 10)：鄰格合法地板 z=12
        terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0409,
                    z: 12,
                    height: 0,
                    hue: 0,
                    flags: tile_flags::SURFACE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);
        assert_eq!(
            assets.try_resolve_spawn_z(0, 10, 10, 0),
            Some(12),
            "佔位空格應採用鄰近地板 z=12 而非回聲 z=0"
        );

        // 孤立佔位格（鄰近無任何地板）維持回聲相容行為
        let isolated =
            AssetManager::from_memory_terrain(MemoryTerrain::new().with_flat_map(0, 20, 20, 0));
        assert_eq!(isolated.try_resolve_spawn_z(0, 5, 5, 0), Some(0));

        // 鄰格二樓地板（>= 18）不得把地面層出生拉上高處
        let mut high = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        high = high.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0409,
                    z: 25,
                    height: 0,
                    hue: 0,
                    flags: tile_flags::SURFACE,
                }],
            },
        );
        let assets_high = AssetManager::from_memory_terrain(high);
        assert_eq!(
            assets_high.try_resolve_spawn_z(0, 10, 10, 0),
            Some(0),
            "高處鄰格地板不得拉升地面層出生"
        );
    }

    #[test]
    fn test_asset_manager_los_wall_open_and_bounds() {
        let wall = TileColumn {
            land: LandTileSample {
                terrain_id: 3,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 1,
                z: 0,
                height: 20,
                hue: 0,
                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
            }],
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 64, 64, 0)
            .with_tile(0, 10, 5, wall);
        let assets = AssetManager::from_memory_terrain(terrain);
        assert!(!assets.has_line_of_sight(0, (5, 5, 0), (15, 5, 0)));
        assert!(assets.has_line_of_sight(0, (5, 6, 0), (15, 6, 0)));
        assert!(assets.has_line_of_sight(0, (5, 5, 0), (5, 5, 0)));
        assert!(!assets.has_line_of_sight(0, (-5, 5, 0), (15, 5, 0)));
        assert!(!assets.has_line_of_sight(9, (5, 5, 0), (15, 5, 0)));
        assert!(!assets.has_line_of_sight(0, (5, 5, 0), (i32::MAX, 5, 0)));
        assert!(assets.get_tile_info(0, 1, 1).is_some());
        assert!(assets.get_tile_info(0, -1, 1).is_none());
    }

    #[test]
    fn test_load_world_map() {
        let asset_manager = AssetManager::new();

        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/world-map.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let world_map = asset_manager
            .load_world_map(&test_path)
            .expect("無法載入世界地圖");
        assert!(world_map.block_count() > 0, "區塊數量應大於 0");

        // 測試緩存機制
        let _world_map2 = asset_manager
            .load_world_map(&test_path)
            .expect("無法載入世界地圖");
        assert_eq!(asset_manager.cache_size(), 1, "緩存中應有 1 個資源");

        // 測試讀取第一個區塊
        let block = world_map.get_block(0).expect("無法讀取區塊 0");
        assert_eq!(block.id, 0, "區塊 ID 應為 0");
    }

    #[test]
    fn test_load_mob_registry() {
        let asset_manager = AssetManager::new();

        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/mob-registry.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let mob_registry = asset_manager
            .load_mob_registry(&test_path)
            .expect("無法載入生物註冊表");
        assert!(mob_registry.chunk_count() > 0, "區塊數量應大於 0");

        // 測試緩存機制
        let _mob_registry2 = asset_manager
            .load_mob_registry(&test_path)
            .expect("無法載入生物註冊表");
        assert_eq!(asset_manager.cache_size(), 1, "緩存中應有 1 個資源");

        // 測試讀取第一個區塊
        let chunk = mob_registry.get_chunk(0).expect("無法讀取區塊 0");
        assert!(!chunk.is_empty(), "區塊不應為空");
    }

    #[test]
    fn test_load_physics_traits() {
        let asset_manager = AssetManager::new();

        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/physics-traits.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let physics_traits = asset_manager
            .load_physics_traits(&test_path)
            .expect("無法載入物理特徵");
        assert!(physics_traits.chunk_count() > 0, "區塊數量應大於 0");

        // 測試緩存機制
        let _physics_traits2 = asset_manager
            .load_physics_traits(&test_path)
            .expect("無法載入物理特徵");
        assert_eq!(asset_manager.cache_size(), 1, "緩存中應有 1 個資源");

        // 測試讀取第一個區塊
        let chunk = physics_traits.get_chunk(0).expect("無法讀取區塊 0");
        assert!(!chunk.is_empty(), "區塊不應為空");
    }

    #[test]
    fn test_load_string_table() {
        let asset_manager = AssetManager::new();

        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/string-table.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let string_table = asset_manager
            .load_string_table(&test_path)
            .expect("無法載入字串表");
        assert!(string_table.chunk_count() > 0, "區塊數量應大於 0");

        // 測試緩存機制
        let _string_table2 = asset_manager
            .load_string_table(&test_path)
            .expect("無法載入字串表");
        assert_eq!(asset_manager.cache_size(), 1, "緩存中應有 1 個資源");

        // 測試讀取第一個區塊
        let chunk = string_table.get_chunk(0).expect("無法讀取區塊 0");
        assert!(!chunk.is_empty(), "區塊不應為空");
    }

    #[test]
    fn test_cache_management() {
        let asset_manager = AssetManager::new();

        // 測試路徑需要根據實際情況調整
        let world_map_path = PathBuf::from("data/world-map.rpx");
        let mob_registry_path = PathBuf::from("data/mob-registry.rpx");

        if !world_map_path.exists() || !mob_registry_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        // 載入兩個資源
        let _ = asset_manager
            .load_world_map(&world_map_path)
            .expect("無法載入世界地圖");
        let _ = asset_manager
            .load_mob_registry(&mob_registry_path)
            .expect("無法載入生物註冊表");

        assert_eq!(asset_manager.cache_size(), 2, "緩存中應有 2 個資源");

        // 移除一個資源
        asset_manager.remove_from_cache(&world_map_path);
        assert_eq!(asset_manager.cache_size(), 1, "緩存中應有 1 個資源");

        // 清除緩存
        asset_manager.clear_cache();
        assert_eq!(asset_manager.cache_size(), 0, "緩存應為空");
    }

    #[test]
    fn test_load_world_assets_missing_path_returns_err_no_panic() {
        let missing = PathBuf::from("data/definitely_missing_world_map_12345.rpx");
        let err = match AssetManager::load_world_assets(&missing, None) {
            Ok(_) => panic!("不存在的地圖路徑應回傳錯誤"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("definitely_missing_world_map_12345.rpx"),
            "錯誤訊息應包含明確路徑，實際: {}",
            msg
        );
    }

    #[test]
    fn test_memory_terrain_oob_and_unknown_map_no_panic() {
        let terrain = MemoryTerrain::new().with_flat_map(0, 128, 128, 10);
        let assets = AssetManager::from_memory_terrain(terrain);

        assert!(assets.has_terrain_map(0));
        assert!(!assets.has_terrain_map(5));
        assert!(assets.query_tile(0, -1, 10).is_none());
        assert!(assets.query_tile(0, 10, -5).is_none());
        assert!(assets.query_tile(0, 128, 10).is_none());
        assert!(assets.query_tile(0, i32::from(u16::MAX), 10).is_none());
        assert!(assets.query_tile(99, 10, 10).is_none());

        assert_eq!(assets.resolve_spawn_z(99, 10, 10, 7), 7);
        assert_eq!(assets.resolve_spawn_z(0, 10, 10, 0), 10);
        assert!(assets.can_move_step(0, 127, 10, 10, 128, 10).is_none());
        assert!(assets.can_move_step(0, 0, 0, 10, -1, 0).is_none());
    }

    fn obstacle(x: i32, y: i32, z: i8, height: u8, flags: u64) -> DynamicObstacle {
        DynamicObstacle {
            map_id: 0,
            x,
            y,
            z,
            height,
            flags,
            is_open: false,
        }
    }

    #[test]
    fn test_dynamic_obstacle_height_clearance_and_open_door_exemption() {
        let terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        let assets = AssetManager::from_memory_terrain(terrain);
        let step = |obstacles: &[DynamicObstacle]| {
            assets.can_move_step_with_obstacles(0, 10, 10, 0, 11, 10, obstacles)
        };

        // 同層實心牆（z=0、高 20）與角色 [0,16) 重疊 → 阻擋
        assert!(step(&[obstacle(11, 10, 0, 20, tile_flags::IMPASSABLE)]).is_none());
        // 高空天花板（z=20）不與角色身高區間重疊 → 允許通過
        assert!(step(&[obstacle(11, 10, 20, 20, tile_flags::IMPASSABLE)]).is_some());
        // 純可站立平面地板即使帶 IMPASSABLE 也不阻擋
        assert!(
            step(&[obstacle(
                11,
                10,
                0,
                0,
                tile_flags::IMPASSABLE | tile_flags::SURFACE
            )])
            .is_some()
        );

        // 已開啟的門扇豁免；關閉的門扇保留阻擋
        let mut open_door = obstacle(11, 10, 0, 20, tile_flags::IMPASSABLE | tile_flags::WALL);
        open_door.is_open = true;
        assert!(step(&[open_door]).is_some());
        assert!(
            step(&[obstacle(
                11,
                10,
                0,
                20,
                tile_flags::IMPASSABLE | tile_flags::WALL
            )])
            .is_none()
        );
    }

    #[test]
    fn test_diagonal_dynamic_corner_block_rejects_step() {
        let terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        let assets = AssetManager::from_memory_terrain(terrain);

        // 斜向 (10,10)->(11,11)：兩側正交格 (11,10)/(10,11) 被封死時禁止斜切
        let sides = [
            obstacle(11, 10, 0, 20, tile_flags::IMPASSABLE | tile_flags::WALL),
            obstacle(10, 11, 0, 20, tile_flags::IMPASSABLE | tile_flags::WALL),
        ];
        assert!(assets
            .can_move_step_with_obstacles(0, 10, 10, 0, 11, 11, &sides)
            .is_none());

        // 任一側正交格被實體障礙封死即拒絕，避免沿牆角斜切穿入建築
        assert!(assets
            .can_move_step_with_obstacles(0, 10, 10, 0, 11, 11, &sides[..1])
            .is_none());
    }

    #[test]
    fn test_missing_block_step_is_rejected() {
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 64, 64, 5)
            .with_missing_tile(0, 11, 10)
            .with_missing_tile(0, 10, 11);
        let assets = AssetManager::from_memory_terrain(terrain);

        assert!(assets.query_tile(0, 11, 10).is_none());
        // 缺塊目標：無地表／靜態物資料可驗證，必須拒絕（禁止 2D 放行）
        assert!(assets.can_move_step(0, 10, 10, 5, 11, 10).is_none());
        // 對角線：任一側缺塊即無法驗證淨空，必須拒絕
        assert!(assets.can_move_step(0, 10, 10, 5, 11, 11).is_none());
        // 地圖邊界外仍拒絕，且不 panic
        assert!(assets.can_move_step(0, 63, 10, 5, 64, 10).is_none());
        assert!(assets.can_move_step(0, 0, 0, 5, -1, -1).is_none());
        assert!(assets.can_move_step(0, 63, 63, 5, 64, 64).is_none());
        // 未載入地圖不回退
        assert!(assets.can_move_step(9, 1, 1, 0, 2, 1).is_none());
    }

    #[test]
    fn test_get_average_z_uses_flattest_diagonal() {
        // 全平坦：四頂點同高
        assert_eq!(WorldMap::average_land_quad(10, 10, 10, 10), 10);
        // 兩組對角線高差相同時取 (本格, 右下) 平均，而非單一左上角頂點 Z
        assert_eq!(WorldMap::average_land_quad(20, 0, 20, 0), 10);
        // 陡坡交界：取較平緩的左右對角線平均（10,10），不得回傳左上角 20
        assert_eq!(WorldMap::average_land_quad(20, 10, 10, 0), 10);
        // 緩坡：(本格, 右下) 平均 11
        assert_eq!(WorldMap::average_land_quad(10, 11, 13, 12), 11);
        // 負值向下取整（ServUO FloorAverage）
        assert_eq!(WorldMap::average_land_quad(-3, -3, -3, -2), -3);
        assert_eq!(WorldMap::average_land_quad(-21, -21, -20, -20), -21);
    }

    #[test]
    fn test_can_move_step_blocks_penetrating_covered_cave_floor() {
        // 模擬地表樓板 z=10 覆蓋的挖深地底 Land z=-20（洞穴底層）：由 z=0 上方不得穿透墜入
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 32, 32, 0)
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 3,
                        z: -20,
                        flags: 0,
                    },
                    statics: vec![StaticTileSample {
                        item_id: 0x04A9,
                        z: 10,
                        height: 0,
                        hue: 0,
                        flags: tile_flags::SURFACE,
                    }],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);
        // 地底 -20 雖在 MAX_STEP_DOWN(20) 內，但被上方 Surface 覆蓋，不得穿透
        assert!(assets.can_move_step(0, 10, 10, 0, 11, 10).is_none());
    }

    #[test]
    fn test_can_move_step_new_haven_3501_2507_does_not_sink_into_void() {
        // Trammel (3501, 2507) 周邊：目標格為無 Land 高度之佔位資料且無任何 Static Surface，
        // 鄰格城牆牆基 z=0 不得把 z=16 的角色往下拉入無支撐的虛空地層。
        let terrain = MemoryTerrain::new()
            .with_flat_map(1, 3600, 2600, 16)
            .with_tile(
                1,
                3501,
                2507,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0,
                        z: 0,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                1,
                3501,
                2508,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 3,
                        z: 16,
                        flags: 0,
                    },
                    statics: vec![StaticTileSample {
                        item_id: 0x0022,
                        z: 0,
                        height: 20,
                        hue: 0,
                        flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                    }],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);
        let res = assets.can_move_step(1, 3500, 2507, 16, 3501, 2507);
        assert_eq!(
            res.map(|r| r.new_z),
            Some(16),
            "佔位虛空格不得把角色下墜 16 單位至無支撐地層"
        );
    }

    #[test]
    fn test_memory_terrain_step_height_walls_water_bridge_and_diagonal() {
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
        // (11, 10) 可攀升高度 z=10 (<= MAX_LAND_STEP_UP)
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 10,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        // (12, 10) 過高懸崖 z=35 (35 - 10 = 25 > MAX_LAND_STEP_UP)
        terrain = terrain.with_tile(
            0,
            12,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 35,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        // (10, 11) 牆壁阻擋
        terrain = terrain.with_tile(
            0,
            10,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 311,
                    z: 0,
                    height: 20,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        // (10, 12) 純水域阻擋
        terrain = terrain.with_tile(
            0,
            10,
            12,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x00A8,
                    z: 0,
                    flags: tile_flags::WET | tile_flags::IMPASSABLE,
                },
                statics: Vec::new(),
            },
        );
        // (10, 13) 水域上有橋樑覆蓋 -> 可站在橋上 z=2
        terrain = terrain.with_tile(
            0,
            10,
            13,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x00A8,
                    z: 0,
                    flags: tile_flags::WET | tile_flags::IMPASSABLE,
                },
                statics: vec![StaticTileSample {
                    item_id: 1193,
                    z: 0,
                    height: 4,
                    hue: 0,
                    flags: tile_flags::BRIDGE | tile_flags::SURFACE,
                }],
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);

        // 爬升 z=0 -> z=10 成功（真實 Land 上限）
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 10 })
        );
        // 攀登過高懸崖 z=10 -> z=35 失敗
        assert!(assets.can_move_step(0, 11, 10, 10, 12, 10).is_none());
        // 撞牆失敗
        assert!(assets.can_move_step(0, 10, 10, 0, 10, 11).is_none());
        // 踏入純水域失敗
        assert!(assets.can_move_step(0, 10, 11, 0, 10, 12).is_none());
        // 踏上水上橋樑成功
        assert_eq!(
            assets.can_move_step(0, 9, 13, 0, 10, 13),
            Some(MoveStepResolution { new_z: 2 })
        );
        // 對角線穿牆防呆：從 (10, 10) 斜走至 (11, 11)，因側格 (10, 11) 是牆壁故受阻
        assert!(assets.can_move_step(0, 10, 10, 0, 11, 11).is_none());
    }

    #[test]
    fn test_placeholder_water_void_is_not_walkable_but_plank_over_water_is() {
        let placeholder = |statics: Vec<StaticTileSample>| TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics,
        };
        let plank = || StaticTileSample {
            item_id: 0x07CD,
            z: -3,
            height: 1,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let water = || StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET | tile_flags::IMPASSABLE,
        };
        let mut terrain = MemoryTerrain::new().with_flat_map(1, 32, 32, 0);
        // 碼頭木板（表面 z=-2）與周邊靜態地板鋪設區
        for (x, y) in [(10u16, 10u16), (9, 9), (9, 10), (9, 11), (11, 9), (11, 10)] {
            terrain = terrain.with_tile(1, x, y, placeholder(vec![plank()]));
        }
        // (11, 10) 木棧道疊在水面上 → 具 Surface 支撐可通行
        terrain = terrain.with_tile(1, 11, 10, placeholder(vec![water(), plank()]));
        // (10, 11) 僅有純水體靜態 → 不可通行
        terrain = terrain.with_tile(1, 10, 11, placeholder(vec![water()]));
        // (10, 9) 空白佔位格（無真實 Land、無 Surface 支撐）→ 不可由碼頭木板踏入
        terrain = terrain.with_tile(1, 10, 9, placeholder(Vec::new()));
        let assets = AssetManager::from_memory_terrain(terrain);

        // 從碼頭木板跨出到無明確 Surface 支撐的佔位格（碼頭岸壁地底／水面上空）→ 拒絕
        assert!(
            assets.can_move_step(1, 10, 10, -2, 10, 9).is_none(),
            "無 Surface 支撐的佔位格不得由碼頭木板踏入"
        );
        // 純水域 → 拒絕
        assert!(
            assets.can_move_step(1, 10, 10, -2, 10, 11).is_none(),
            "純 Wet 水域不得讓陸地生物踏入"
        );
        // 疊加在水面且具 Surface 的靜態木棧道 → 允許
        assert_eq!(
            assets.can_move_step(1, 10, 10, -2, 11, 10),
            Some(MoveStepResolution { new_z: -2 }),
            "水面上的靜態木棧道應可站立"
        );
    }

    /// 由碼頭木板跨向「緊鄰岸上實陸的泥土缺口」應放行，但同一條件的海面缺口仍須阻擋：
    /// 目標佔位格落腳高度等於自身 Land 高度，且具備陸側乾燥證據（同層空白內陸鄰格、
    /// 同層可站立鋪面或同層貼地建築）。木板底下被結構覆蓋的水體不得計入開放海面，
    /// 否則碼頭旁的岸帶會被誤判為外海而要求繞行。
    #[test]
    fn test_plank_to_adjacent_dry_dirt_gap_is_walkable() {
        let placeholder = |statics: Vec<StaticTileSample>| TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics,
        };
        let plank = || StaticTileSample {
            item_id: 0x07CD,
            z: -3,
            height: 1,
            hue: 0,
            flags: tile_flags::SURFACE,
        };
        let water = || StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET | tile_flags::IMPASSABLE,
        };

        // 以 (11,10) 為中心鋪滿半徑 2 的空白佔位陸地（無鋪面、無結構），
        // 避免記憶體地形預設的非佔位地表被誤判為「岸上可走鋪面」。
        // 注意：此 fixture 刻意不含任何 WALL／ROOF（R1），陸側證據只能來自乾燥鄰格本身。
        let build = |with_wet_neighbor: bool| {
            let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
            for y in 8u16..=12 {
                for x in 9u16..=13 {
                    terrain = terrain.with_tile(0, x, y, placeholder(Vec::new()));
                }
            }
            // 碼頭木板 (10,10) 表面 z=-2；此處不放任何 WALL／ROOF 作為抬升證據
            terrain = terrain.with_tile(0, 10, 10, placeholder(vec![plank()]));
            // 海面水體僅出現在被木板覆蓋的 (13,10)（碼頭底下的水體），不屬開放海面
            terrain = terrain.with_tile(0, 13, 10, placeholder(vec![water(), plank()]));
            if with_wet_neighbor {
                // 對照組：唯一的陸側鄰格 (11,11) 為裸露海面 → 仍屬海面缺口
                terrain = terrain.with_tile(0, 11, 11, placeholder(vec![water()]));
            }
            terrain
        };

        let assets = AssetManager::from_memory_terrain(build(false));
        assert_eq!(
            assets.can_move_step(0, 10, 10, -2, 11, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "碼頭木板應可跨入緊鄰乾燥陸地的泥土缺口並抬升至 z=0"
        );
        // 三關卡（移動／站立／生成）在無結構 fixture 下必須同值（R1/R6）
        let standable = assets.is_land_standable_at(0, 11, 10, 0);
        let spawn_clear =
            crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, 11, 10, 0);
        assert!(standable, "乾燥泥土缺口應可站立（與移動端同值）");
        assert!(spawn_clear, "乾燥泥土缺口應可生成（與移動端同值）");
        assert_eq!(
            assets.can_move_step(0, 10, 10, -2, 11, 10).is_some(),
            standable,
            "can_move_step 與 is_land_standable_at 必須同值"
        );
        assert_eq!(
            standable, spawn_clear,
            "is_land_standable_at 與 is_spawn_tile_clear 必須同值"
        );

        // 對照：同樣的木板與泥土缺口，但陸側鄰格同樣是裸露海面 → 仍屬海面缺口，拒絕
        let wet_assets = AssetManager::from_memory_terrain(build(true));
        assert!(
            wet_assets
                .can_move_step(0, 10, 10, -2, 11, 10)
                .is_none(),
            "四周皆貼海的佔位格不得由碼頭木板踏入"
        );
        // 拒絕情境下三關卡亦須同值
        let wet_standable = wet_assets.is_land_standable_at(0, 11, 10, 0);
        let wet_spawn_clear =
            crate::core::ecs::systems::spawner::is_spawn_tile_clear(&wet_assets, 0, 11, 10, 0);
        assert!(
            !wet_standable && !wet_spawn_clear,
            "貼海缺口的三關卡應一致拒絕（站立 {wet_standable}／生成 {wet_spawn_clear}）"
        );
        assert_eq!(
            wet_assets.can_move_step(0, 10, 10, -2, 11, 10).is_some(),
            wet_standable,
            "貼海缺口下 can_move_step 與 is_land_standable_at 必須同值"
        );
    }

    #[test]
    fn test_isolated_trestle_to_wild_coast_z0_three_checkpoints_agree() {
        let placeholder = |statics: Vec<StaticTileSample>| TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics,
        };
        let plank = || StaticTileSample {
            item_id: 0x07CD,
            z: -3,
            height: 1,
            hue: 0,
            flags: tile_flags::SURFACE,
        };
        let water = || StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET | tile_flags::IMPASSABLE,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        for y in 8u16..=12 {
            for x in 9u16..=13 {
                terrain = terrain.with_tile(0, x, y, placeholder(Vec::new()));
            }
        }
        terrain = terrain.with_tile(0, 10, 10, placeholder(vec![plank()]));
        terrain = terrain.with_tile(0, 13, 10, placeholder(vec![water(), plank()]));
        let assets = AssetManager::from_memory_terrain(terrain);

        assert_eq!(
            assets.can_move_step(0, 10, 10, -2, 11, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "無任何 WALL／ROOF 的獨立棧橋仍須能走上曠野海岸 z=0"
        );
        // 三關卡（移動／站立／生成）在「無 WALL／ROOF 的獨立棧橋／曠野海岸」fixture
        // 下必須同值，不得再出現「走得上去卻站不住」造成 NPC 乒乓傳送（R1/R6）。
        let standable = assets.is_land_standable_at(0, 11, 10, 0);
        let spawn_clear =
            crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, 11, 10, 0);
        assert!(standable, "曠野海岸落點應可站立（與移動端同值）");
        assert!(spawn_clear, "曠野海岸落點應可生成（與移動端同值）");
        assert_eq!(
            assets.can_move_step(0, 10, 10, -2, 11, 10).is_some(),
            standable,
            "can_move_step 與 is_land_standable_at 在無結構 fixture 下必須同值"
        );
        assert_eq!(
            standable, spawn_clear,
            "is_land_standable_at 與 is_spawn_tile_clear 在無結構 fixture 下必須同值"
        );
        // 對稱性：同一對相鄰格由岸格 z=0 下行至碼頭木板 z=-2 亦須放行，
        // 不得出現「下得去、上不來」的方向相依判定。
        assert_eq!(
            assets.can_move_step(0, 11, 10, 0, 10, 10),
            Some(MoveStepResolution { new_z: -2 }),
            "岸格應可對稱下行至碼頭木板，不得出現方向相依"
        );
    }

    #[test]
    fn test_bridge_ramp_multi_level_no_falling() {
        // 模擬 map_id=2 (1522,1579) 鄰近：world-map.rpx 全零佔位地表 + 橋面斜坡。
        let mut terrain = MemoryTerrain::new().with_flat_map(2, 2048, 1600, 0);
        const BX: u16 = 1522;
        const BY: u16 = 1579;
        let flat = |terrain: MemoryTerrain, x: u16, y: u16| {
            terrain.with_tile(
                2,
                x,
                y,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0,
                        z: 0,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
        };
        for x in BX..=BX + 3 {
            for y in BY..=BY + 1 {
                terrain = flat(terrain, x, y);
            }
        }
        // 橋面靜態物件：BRIDGE|SURFACE，表面高度 = z + height/2
        let bridge = |z: i8| StaticTileSample {
            item_id: 0x0083,
            z,
            height: 8,
            hue: 0,
            flags: tile_flags::BRIDGE | tile_flags::SURFACE,
        };
        terrain = terrain.with_tile(
            2,
            BX,
            BY,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![bridge(0)], // 表面 z=4
            },
        );
        terrain = terrain.with_tile(
            2,
            BX + 1,
            BY,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![bridge(8)], // 表面 z=12
            },
        );
        terrain = terrain.with_tile(
            2,
            BX + 2,
            BY,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![bridge(12)], // 表面 z=16
            },
        );

        // 過高橋階（+20 > MAX_STEP_UP）置於獨立格，驗證受阻
        terrain = terrain.with_tile(
            2,
            BX + 3,
            BY + 1,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0083,
                    z: 0,
                    height: 40,
                    hue: 0,
                    flags: tile_flags::BRIDGE | tile_flags::SURFACE,
                }], // 表面 z=20
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);

        // 從橋面起點站立 z=4 登上下一格 z=12（舊邏輯會因「幻象地面」掉回 z=0）
        assert_eq!(
            assets.can_move_step(2, BX as i32, BY as i32, 4, BX as i32 + 1, BY as i32),
            Some(MoveStepResolution { new_z: 12 })
        );
        // 續往最高處 z=12 -> z=16（+4 <= MAX_STEP_UP）
        assert_eq!(
            assets.can_move_step(2, BX as i32 + 1, BY as i32, 12, BX as i32 + 2, BY as i32),
            Some(MoveStepResolution { new_z: 16 })
        );
        // 從最高處往回下降 z=16 -> z=12（-4 <= MAX_STEP_DOWN）
        assert_eq!(
            assets.can_move_step(2, BX as i32 + 2, BY as i32, 16, BX as i32 + 1, BY as i32),
            Some(MoveStepResolution { new_z: 12 })
        );
        // 回到起點 z=12 -> z=4（-8 <= MAX_STEP_DOWN）
        assert_eq!(
            assets.can_move_step(2, BX as i32 + 1, BY as i32, 12, BX as i32, BY as i32),
            Some(MoveStepResolution { new_z: 4 })
        );
        // 純佔位地面（無靜態表面）仍回退到 fallback_z，不掉落
        assert_eq!(
            assets.can_move_step(2, BX as i32, BY as i32 + 1, 0, BX as i32 + 1, BY as i32 + 1),
            Some(MoveStepResolution { new_z: 0 })
        );
        // 跨越過高橋階（+20 > MAX_STEP_UP）受阻
        assert!(
            assets
                .can_move_step(
                    2,
                    BX as i32 + 2,
                    BY as i32 + 1,
                    0,
                    BX as i32 + 3,
                    BY as i32 + 1
                )
                .is_none()
        );
        // 查無圖格（越界）安全回退，不 panic
        assert_eq!(assets.resolve_spawn_z(2, 9999, 9999, 7), 7);
        assert!(
            assets
                .can_move_step(2, BX as i32, BY as i32, 0, BX as i32 + 10000, BY as i32)
                .is_none()
        );
    }

    #[test]
    fn test_placeholder_land_preserves_hint_and_respects_statics() {
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        // 模擬 world-map.rpx 全零佔位地表 (terrain_id=0, z=0, flags=0)
        for x in 8..=14u16 {
            for y in 8..=14u16 {
                terrain = terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0,
                            z: 0,
                            flags: 0,
                        },
                        statics: Vec::new(),
                    },
                );
            }
        }
        // (10, 9): 木階 z=10, height=4 (bridge -> 頂面 z=12)
        terrain = terrain.with_tile(
            0,
            10,
            9,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0739,
                    z: 10,
                    height: 5,
                    hue: 0,
                    flags: tile_flags::BRIDGE | tile_flags::SURFACE,
                }],
            },
        );
        // (11, 10): 不可通行牆壁 (z=10, h=20)
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0136,
                    z: 10,
                    height: 20,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        // (10, 11): 純水域 (z=10)
        terrain = terrain.with_tile(
            0,
            10,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x1797,
                    z: 10,
                    height: 0,
                    hue: 0,
                    flags: tile_flags::WET,
                }],
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);
        assert_eq!(assets.resolve_spawn_z(0, 10, 10, 10), 10);
        // 往西走平地應維持 z=10，不可掉回 0
        assert_eq!(
            assets.can_move_step(0, 10, 10, 10, 9, 10),
            Some(MoveStepResolution { new_z: 10 })
        );
        // 往北踏上木階 z=12，再往南走回街道 z=10
        assert_eq!(
            assets.can_move_step(0, 10, 10, 10, 10, 9),
            Some(MoveStepResolution { new_z: 12 })
        );
        assert_eq!(
            assets.can_move_step(0, 10, 9, 12, 10, 10),
            Some(MoveStepResolution { new_z: 10 })
        );
        // 撞牆與踏入純水域皆受阻
        assert!(assets.can_move_step(0, 10, 10, 10, 11, 10).is_none());
        assert!(assets.can_move_step(0, 10, 10, 10, 10, 11).is_none());
    }

    #[test]
    fn test_resolve_login_position_corrects_buried_z_and_blocked_tile() {
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 5);
        terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x3,
                    z: 5,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        // 完全阻擋格：地表被不可通行高牆覆蓋
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x3,
                    z: 5,
                    flags: tile_flags::IMPASSABLE,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0136,
                    z: 5,
                    height: 40,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);

        // z 埋入地表 → 校準回合法高度
        let (x, y, z) = assets.resolve_login_position(0, 10, 10, -20);
        assert_eq!((x, y), (10, 10));
        assert_eq!(z, 5);

        // 阻擋格 → 落在 1～2 格內且可站立
        let (bx, by, bz) = assets.resolve_login_position(0, 11, 10, 5);
        assert_ne!((bx, by), (11, 10));
        assert!(bx.abs_diff(11) <= 2 && by.abs_diff(10) <= 2);
        assert_eq!(assets.try_resolve_spawn_z(0, bx, by, bz), Some(bz));

        // 四面牆壁包圍的可站立格（自身可站立但 8 方向皆無法步進）→ 自動移至 1～2 格內可移動格
        let mut walled = MemoryTerrain::new().with_flat_map(0, 20, 20, 5);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                walled = walled.with_tile(
                    0,
                    (10 + dx) as u16,
                    (10 + dy) as u16,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0x3,
                            z: 5,
                            flags: tile_flags::IMPASSABLE,
                        },
                        statics: vec![StaticTileSample {
                            item_id: 0x0136,
                            z: 5,
                            height: 40,
                            hue: 0,
                            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                        }],
                    },
                );
            }
        }
        let walled_assets = AssetManager::from_memory_terrain(walled);
        let (wx, wy, wz) = walled_assets.resolve_login_position(0, 10, 10, 5);
        assert_ne!((wx, wy), (10, 10), "被四面圍死的格點應移動至可逃脫格");
        assert!(wx.abs_diff(10) <= 2 && wy.abs_diff(10) <= 2);
        assert!(walled_assets.can_escape_from(0, wx, wy, wz));
    }

    #[test]
    fn test_placeholder_land_under_wall_falls_back_to_ground() {
        // 模擬 Britain 下水道／城牆底下：佔位地表 + 一格內既有可走靜態表面
        //（牆面走道 z=27）卻被同格牆基/門檻（z=27..30）阻擋，舊邏輯會回傳空表面導致卡位。
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        // 街道 (10, 10)：乾淨佔位地表
        terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        // 城牆底下 (10, 11)：表面 z=27 被高度 3 的牆基（z=27..30）阻擋
        terrain = terrain.with_tile(
            0,
            10,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![
                    StaticTileSample {
                        item_id: 0x0739,
                        z: 27,
                        height: 0,
                        hue: 0,
                        flags: tile_flags::SURFACE,
                    },
                    StaticTileSample {
                        item_id: 0x0136,
                        z: 27,
                        height: 3,
                        hue: 0,
                        flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                    },
                ],
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);

        // 從街道 z=0 可順暢穿過城牆底下，落點回落地表 z=0，不卡位
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 10, 11),
            Some(MoveStepResolution { new_z: 0 }),
            "城牆底下佔位地表在靜態表面被阻擋時仍應回退地表高度"
        );
        assert_eq!(
            assets.resolve_spawn_z(0, 10, 11, 0),
            0,
            "城牆底下出生 Z 回退地表高度"
        );
    }

    #[test]
    fn test_placeholder_land_remains_blocked_when_body_height_blocked() {
        // 佔位地表上若門檻/門直接佔據玩家身高區間（z=0..20），則仍不可通行。
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        terrain = terrain.with_tile(
            0,
            10,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0136,
                    z: 0,
                    height: 20,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);
        assert!(
            assets.can_move_step(0, 10, 10, 0, 10, 11).is_none(),
            "佔據身體區間的門檻應仍然阻擋通行"
        );
    }

    /// z=10 石牆過道：佔位地表上方有低矮拱楣，檢查垂直淨空邊界
    #[test]
    fn test_z10_stone_passage_vertical_clearance_boundaries() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let lintel = |z: i8| StaticTileSample {
            item_id: 0x00D1,
            z,
            height: 5,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        // x=10 為起點；x=11..=14 為不同高度的拱楣（z=10 頭頂極限 = 26，z=0 頭頂極限 = 16）
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        for (x, statics) in [
            (10u16, Vec::new()),
            (11, vec![lintel(26)]),
            (12, vec![lintel(25)]),
            (13, vec![lintel(15)]),
            (14, vec![lintel(16)]),
        ] {
            terrain = terrain.with_tile(
                0,
                x,
                10,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        assert_eq!(
            assets.can_move_step(0, 10, 10, 10, 11, 10),
            Some(MoveStepResolution { new_z: 10 }),
            "拱楣底緣 = 頭頂極限時 z=10 應可通行且維持 z=10"
        );
        assert_eq!(
            assets.can_move_step(0, 11, 10, 10, 12, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "z=10 淨空不足時應降到地面 z=0 穿過，不卡位"
        );
        assert!(
            assets.can_move_step(0, 12, 10, 0, 13, 10).is_none(),
            "拱楣壓到地面頭頂（z=15 < 16）應不可通行"
        );
        assert_eq!(
            assets.can_move_step(0, 13, 10, 10, 14, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "地面頭頂剛好不碰（z=16）時應可下落至 z=0"
        );
        // 缺塊：無地形／靜態物資料可驗證，必須拒絕步進（禁止 2D 放行）
        let missing = AssetManager::from_memory_terrain(
            MemoryTerrain::new()
                .with_flat_map(0, 20, 20, 0)
                .with_missing_tile(0, 11, 10),
        );
        assert!(
            missing.can_move_step(0, 10, 10, 10, 11, 10).is_none(),
            "區塊缺失時不得以原高度放行"
        );
    }

    #[test]
    fn test_stone_wall_gap_ground_and_wall_walk_passable() {
        // 石牆缺口／內側：佔位地表上只有牆頂樓板（z=27）的格點，
        // 地面高度 z=0 仍應可通行；牆頂樓板之間也應可正常行走。
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let floor = || StaticTileSample {
            item_id: 0x04A9,
            z: 27,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE,
        };
        let wall_base = || StaticTileSample {
            item_id: 0x0136,
            z: 0,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        for (x, y, statics) in [
            (10u16, 10u16, Vec::new()),
            (11, 10, vec![floor(), wall_base()]), // 實體牆：地面牆基 + 牆頂樓板
            (10, 11, vec![floor()]),              // 缺口／牆底通道：僅牆頂樓板
            (11, 11, vec![floor()]),
            (10, 12, vec![floor()]),
            (11, 12, vec![floor()]),
        ] {
            terrain = terrain.with_tile(
                0,
                x,
                y,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        // 缺口進出：地面 z=0 來回皆可走，且不會被憑空拉上牆頂
        for (from, to) in [
            ((10, 10), (10, 11)),
            ((10, 11), (10, 12)),
            ((10, 12), (10, 11)),
        ] {
            assert_eq!(
                assets.can_move_step(0, from.0, from.1, 0, to.0, to.1),
                Some(MoveStepResolution { new_z: 0 }),
                "缺口地面 ({},{}) -> ({},{}) 應可通行且維持 z=0",
                from.0,
                from.1,
                to.0,
                to.1
            );
        }
        // 牆頂走道內側：z=27 樓板之間可正常行走
        assert_eq!(
            assets.can_move_step(0, 10, 11, 27, 10, 12),
            Some(MoveStepResolution { new_z: 27 }),
            "牆頂樓板之間應可於 z=27 行走"
        );
        // 地面牆基仍阻擋，不得因補地面而穿牆
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 10).is_none(),
            "具地面牆基的牆體仍應不可通行"
        );
        // 斜向不得切過實體牆角
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 11).is_none(),
            "斜向步進仍應被側向牆體阻擋"
        );
        // 缺口內斜向移動（兩側正交格皆為可走的牆頂樓板格）應可通行
        assert_eq!(
            assets.can_move_step(0, 10, 11, 0, 11, 12),
            Some(MoveStepResolution { new_z: 0 }),
            "缺口內斜向步進應可通行且維持 z=0"
        );
        // 查無圖塊／越界安全回退，不 panic
        assert!(assets.can_move_step(0, 10, 10, 0, 99, 99).is_none());
    }

    #[test]
    fn test_real_world_assets_britain_sewer_under_wall_passable() {
        let world_map_path = PathBuf::from("data/world-map.rpx");
        let physics_traits_path = PathBuf::from("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            println!("真實資源檔不存在，跳過實檔驗證測試");
            return;
        }

        let assets = AssetManager::load_world_assets(&world_map_path, Some(&physics_traits_path))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");

        // 真實 land 上線後此區語意改變：land z=20（id=0x4/0x408），牆體自 z=20/27 起佔位，
        // 「沿城牆底部的走道」實際是靜態樓板 z=27（0x4AD z=27、0xB07 z=27），
        // 舊版「佔位地表回退 z=0、在地面下 20 格沿牆走」的前提已不存在。
        // 新期望：① z=0 必須一致拒絕（不得在地面下行走，NPC 不沉地防線）
        //         ② 真實走道 z=27 可通行 ③ 牆體本身仍阻擋
        for (fx, fy, tx, ty) in [
            (1495i32, 1660i32, 1496i32, 1660i32),
            (1496, 1660, 1496, 1661),
            (1496, 1661, 1496, 1662),
        ] {
            assert!(
                assets.can_move_step(0, fx, fy, 0, tx, ty).is_none(),
                "({fx},{fy},z=0)->({tx},{ty}) 應被拒絕：真實地面 z=20，z=0 即在地面下行走"
            );
        }
        assert_eq!(
            assets.can_move_step(0, 1496, 1660, 20, 1497, 1660),
            Some(MoveStepResolution { new_z: 27 }),
            "由牆底 z=20 應可踏上 z=27 走道樓板"
        );
        assert_eq!(
            assets.can_move_step(0, 1497, 1660, 27, 1498, 1660),
            Some(MoveStepResolution { new_z: 27 }),
            "牆面走道 z=27 上應可於相鄰樓板間行走"
        );
        // 出生／傳送與移動共用同一套規則：走道格落 27、牆底格落實地 20，不得沉到地面下
        assert_eq!(
            assets.resolve_spawn_z(0, 1497, 1660, 0),
            27,
            "走道格 (1497,1660) 出生應落在走道面 z=27"
        );
        assert_eq!(
            assets.resolve_spawn_z(0, 1496, 1660, 0),
            20,
            "牆底格 (1496,1660) 出生應落在實地 z=20"
        );
        // 牆體仍須阻擋：於 z=20 沿牆 (1496,1660)->(1496,1661) 不得穿越
        assert!(
            assets.can_move_step(0, 1496, 1660, 20, 1496, 1661).is_none(),
            "牆體內部 (1496,1660)->(1496,1661) 於 z=20 不得穿越"
        );
    }

    #[test]
    fn test_real_world_assets_multi_map_and_britain_terrain() {
        let world_map_path = PathBuf::from("data/world-map.rpx");
        let physics_traits_path = PathBuf::from("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            println!("真實資源檔不存在，跳過實檔驗證測試");
            return;
        }

        let assets = AssetManager::load_world_assets(&world_map_path, Some(&physics_traits_path))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");

        let summary = assets.terrain_summary();
        assert_eq!(summary.loaded_maps, vec![0, 1, 2, 3, 4, 5]);
        assert!(summary.has_tile_data);
        assert_eq!(summary.total_blocks, 1_171_705);

        // Britain (1496, 1628) 對齊真實街道高度 z=10，且周邊平地與北側階梯皆可通行
        let spawn_z = assets.resolve_spawn_z(0, 1496, 1628, 10);
        assert_eq!(spawn_z, 10);
        assert_eq!(
            assets.can_move_step(0, 1496, 1628, spawn_z, 1497, 1628),
            Some(MoveStepResolution { new_z: 10 }),
            "Britain (1496,1628) 往東 (1497,1628) 應維持 z=10"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1628, spawn_z, 1496, 1629),
            Some(MoveStepResolution { new_z: 10 }),
            "Britain (1496,1628) 往南 (1496,1629) 應維持 z=10"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1628, spawn_z, 1495, 1628),
            Some(MoveStepResolution { new_z: 10 }),
            "Britain (1496,1628) 往西 (1495,1628) 應維持 z=10"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1628, spawn_z, 1496, 1627),
            Some(MoveStepResolution { new_z: 10 }),
            "Britain (1496,1628) 往北 (1496,1627) 為同層 z=10 平地（無 z=12 木階）"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1627, 12, 1496, 1626),
            Some(MoveStepResolution { new_z: 15 }),
            "從木階 (1496,1627,z=12) 續往北 (1496,1626) 應升至 z=15"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1626, 15, 1496, 1625),
            Some(MoveStepResolution { new_z: 20 }),
            "從木階 (1496,1626,z=15) 進門 (1496,1625) 應升至 z=20"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1626, 17, 1496, 1627),
            Some(MoveStepResolution { new_z: 12 }),
            "從上階 (1496,1626,z=17) 下階 (1496,1627) 應落至靜態表面 z=12"
        );
        assert_eq!(
            assets.can_move_step(0, 1496, 1627, 12, 1496, 1628),
            Some(MoveStepResolution { new_z: 10 }),
            "從木階 (1496,1627,z=12) 往南走回街道 (1496,1628) 應落回 z=10"
        );
        assert!(
            assets
                .can_move_step(0, 1493, 1626, 17, 1493, 1625)
                .is_none(),
            "Sweet Dreams Inn 牆體 (1493,1625) 應不可穿過"
        );
        // Minoc 與 Moonglow 出生高度不變
        assert_eq!(assets.resolve_spawn_z(0, 2476, 413, 0), 15);
        assert_eq!(assets.resolve_spawn_z(0, 4408, 1168, 0), 0);

        // 越界與無效 map_id 不 panic
        assert!(assets.query_tile(0, 7168, 4096).is_none());
        assert!(assets.query_tile(0, -1, -1).is_none());
        assert!(assets.query_tile(9, 100, 100).is_none());
        assert!(assets.can_move_step(0, 7167, 100, 0, 7168, 100).is_none());
    }

    #[test]
    fn test_real_world_assets_heartwood_spawn_and_walkability() {
        let world_map_path = PathBuf::from("data/world-map.rpx");
        let physics_traits_path = PathBuf::from("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            println!("真實資源檔不存在，跳過 Heartwood 實檔驗證測試");
            return;
        }

        let assets = AssetManager::load_world_assets(&world_map_path, Some(&physics_traits_path))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");

        let spawn_z = assets.resolve_spawn_z(1, 6984, 337, 0);
        assert_eq!(spawn_z, 0, "Heartwood (6984, 337) 應落於地面高度 z=0");

        for dx in -1..=1 {
            for dy in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                assert_eq!(
                    assets.can_move_step(1, 6984, 337, spawn_z, 6984 + dx, 337 + dy),
                    Some(MoveStepResolution { new_z: 0 }),
                    "Heartwood (6984, 337) 往 ({}, {}) 應可正常移動至 z=0",
                    6984 + dx,
                    337 + dy
                );
            }
        }

        assert!(
            assets.can_move_step(1, 6982, 336, 0, 6981, 336).is_none(),
            "Heartwood 鄰近實體阻擋物 (6981, 336) 應不可穿過"
        );
    }

    #[test]
    fn test_multi_layer_z10_z20_step_boundaries_no_fall_to_z0() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // 鏡射 (1419,1633)：z=20、高 5 的阻擋牆楣（WALL | IMPASSABLE）
        let lintel = |z: i8| StaticTileSample {
            item_id: 0x00D1,
            z,
            height: 5,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        for (x, statics) in [
            (10u16, Vec::new()),
            (11, vec![lintel(20)]),
            (12, vec![lintel(26)]),
        ] {
            terrain = terrain.with_tile(
                0,
                x,
                10,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        // z=10：牆楣在頭頂（底緣 20 > 腳底 10），降到地面 z=0 穿過，不卡住
        assert_eq!(
            assets.can_move_step(0, 10, 10, 10, 11, 10),
            Some(MoveStepResolution { new_z: 0 })
        );
        // z=20：牆體佔據身體區間，不得誤落至 z=0
        assert!(assets.can_move_step(0, 10, 10, 20, 11, 10).is_none());
        // z=20 前進至底緣 26 的格位：楣在頭頂（非身體區間），沿既有規則降至地面 z=0 穿過
        assert_eq!(
            assets.can_move_step(0, 10, 10, 20, 12, 10),
            Some(MoveStepResolution { new_z: 0 })
        );
        // z=0 地面穿過牆楣下方（頭頂 16 <= 20）
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 0 })
        );
        // 缺塊：無地表／靜態物資料可驗證，任何高度皆拒絕步進
        let missing = AssetManager::from_memory_terrain(
            MemoryTerrain::new()
                .with_flat_map(0, 20, 20, 0)
                .with_missing_tile(0, 11, 10),
        );
        for z in [10i8, 20] {
            assert!(
                missing.can_move_step(0, 10, 10, z, 11, 10).is_none(),
                "z={z} 缺塊步進不得放行"
            );
        }
    }

    #[test]
    fn test_gate_1420_1633_overhead_bridge_and_multi_layer_passage() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let wall_arch = StaticTileSample {
            item_id: 0x00DE,
            z: 45,
            height: 3,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let lintel_20 = StaticTileSample {
            item_id: 0x00D1,
            z: 20,
            height: 5,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let high_bridge_40 = StaticTileSample {
            item_id: 0x071E,
            z: 40,
            height: 10,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BRIDGE,
        };
        let high_bridge_45 = StaticTileSample {
            item_id: 0x0736,
            z: 45,
            height: 5,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BRIDGE,
        };
        let floor_45 = StaticTileSample {
            item_id: 0x051B,
            z: 45,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let low_bridge = StaticTileSample {
            item_id: 0x0083,
            z: 0,
            height: 40,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BRIDGE,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        // 鏡射 (1419..=1420, 1632..=1634) -> (9..=10, 12..=14)
        for (x, y, statics) in [
            (9u16, 12u16, Vec::new()),
            (10, 12, Vec::new()),
            (9, 13, vec![lintel_20, wall_arch]),
            (10, 13, vec![wall_arch]),
            (9, 14, vec![high_bridge_40, high_bridge_45]),
            (10, 14, vec![high_bridge_40, floor_45]),
            // 低矮橋階（z=0, h=40），下方應維持不可穿過
            (12, 14, vec![low_bridge]),
        ] {
            terrain = terrain.with_tile(
                0,
                x,
                y,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        // 1. z=0, 10, 20 穿過門洞 (10,12)->(10,13)->(10,14) 維持原 Z，不跳動
        for z in [0i8, 10, 20] {
            assert_eq!(
                assets.can_move_step(0, 10, 12, z, 10, 13),
                Some(MoveStepResolution { new_z: z })
            );
            assert_eq!(
                assets.can_move_step(0, 10, 13, z, 10, 14),
                Some(MoveStepResolution { new_z: z })
            );
        }

        // 2. z=10 經 (9,13) 降至 z=0 後，下一步進入高架橋下 (9,14) 仍可通行（不再卡死）
        assert_eq!(
            assets.can_move_step(0, 10, 13, 10, 9, 13),
            Some(MoveStepResolution { new_z: 0 })
        );
        assert_eq!(
            assets.can_move_step(0, 9, 13, 0, 9, 14),
            Some(MoveStepResolution { new_z: 0 })
        );

        // 3. z=20 於高架橋下 (10,14)->(9,14) 可通行，但 (10,13)->(9,13) 仍被 z=20 牆體阻擋
        assert_eq!(
            assets.can_move_step(0, 10, 14, 20, 9, 14),
            Some(MoveStepResolution { new_z: 20 })
        );
        assert!(assets.can_move_step(0, 10, 13, 20, 9, 13).is_none());

        // 4. 低矮橋階下方仍禁止穿過
        assert!(assets.can_move_step(0, 11, 14, 0, 12, 14).is_none());

        // 5. 缺塊不得放行（禁止 2D 穿模）
        let missing = AssetManager::from_memory_terrain(
            MemoryTerrain::new()
                .with_flat_map(0, 32, 32, 0)
                .with_missing_tile(0, 10, 13),
        );
        assert!(
            missing.can_move_step(0, 10, 12, 10, 10, 13).is_none(),
            "缺塊步進不得以原 Z 放行"
        );
    }

    #[test]
    fn test_real_world_assets_gate_1420_1633_passage() {
        let world_map_path = PathBuf::from("data/world-map.rpx");
        let physics_traits_path = PathBuf::from("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            println!("真實資源檔不存在，跳過實檔驗證測試");
            return;
        }

        let assets = AssetManager::load_world_assets(&world_map_path, Some(&physics_traits_path))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");

        // map_id=4 (1448x1448) 在 (1420,1633) 越界應安全回傳 None，不 panic
        assert!(assets.query_tile(4, 1420, 1633).is_none());
        assert!(assets.can_move_step(4, 1420, 1632, 0, 1420, 1633).is_none());

        // map_id=0 (1420,1633) 城牆門洞：真實 land z=20（id=0x3EB）。
        // z=0 距地面 20 格 → 三向步進必須一致拒絕（不得落入地面下 20 格）；
        // z=10/20 皆對齊至 z=20 通行（step up 10 ≤ MAX_STEP_UP），不跳 Z、不卡住。
        for z in [0i8, 10, 20] {
            let expected = if z == 0 {
                None
            } else {
                Some(MoveStepResolution { new_z: 20 })
            };
            assert_eq!(
                assets.can_move_step(0, 1420, 1632, z, 1420, 1633),
                expected,
                "(1420,1632,z={z})->(1420,1633) 期望 {expected:?}"
            );
            assert_eq!(
                assets.can_move_step(0, 1420, 1633, z, 1420, 1634),
                expected,
                "(1420,1633,z={z})->(1420,1634) 期望 {expected:?}"
            );
            assert_eq!(
                assets.can_move_step(0, 1420, 1634, z, 1419, 1634),
                expected,
                "(1420,1634,z={z})->(1419,1634) 期望 {expected:?}"
            );
        }
        // (1419,1633) 上的 0x00D1 (z=20, flags=0x4010) 僅具 WALL 而無 IMPASSABLE，屬可通行拱門；
        // 真實 land z=20 下，經拱門的步進一律對齊 z=20；z=0 則必須拒絕（地面下 20 格）。
        assert_eq!(
            assets.can_move_step(0, 1420, 1633, 10, 1419, 1633),
            Some(MoveStepResolution { new_z: 20 })
        );
        assert!(assets.can_move_step(0, 1419, 1633, 0, 1419, 1634).is_none());
        assert_eq!(
            assets.can_move_step(0, 1419, 1633, 20, 1419, 1634),
            Some(MoveStepResolution { new_z: 20 })
        );
    }

    /// 唯讀診斷：以真實 `data/world-map.rpx` 查詢橋面／Britain 下水道／黑塊周邊格位
    #[test]
    fn test_real_rpx_tile_query_readonly_diagnostic() {
        let map_path = PathBuf::from("data/world-map.rpx");
        let pt_path = PathBuf::from("data/physics-traits.rpx");
        if !map_path.exists() || !pt_path.exists() {
            eprintln!("[real-rpx] 本機缺少真實 .rpx，跳過");
            return;
        }
        let assets = match AssetManager::load_world_assets(&map_path, Some(pt_path.as_path())) {
            Ok(a) => a,
            Err(err) => {
                eprintln!("[real-rpx] 載入失敗，跳過: {err}");
                return;
            }
        };
        let summary = assets.terrain_summary();
        eprintln!(
            "[real-rpx] maps={:?} blocks={} tiledata={}",
            summary.loaded_maps, summary.total_blocks, summary.has_tile_data
        );
        // (名稱, 主地圖, 比對地圖, 中心 x, 中心 y)
        let regions: [(&str, u8, u8, i32, i32); 3] = [
            ("黑塊(1413,1714)", 1, 0, 1413, 1714),
            ("下水道過道(1479,1639,z=10)", 4, 0, 1479, 1639),
            ("多層Z(1420,1633)", 4, 0, 1420, 1633),
        ];
        for (name, map_id, cmp_id, cx, cy) in regions {
            for mid in [map_id, cmp_id] {
                eprintln!(
                    "[real-rpx] {name} map={mid} 尺寸={:?} has_map={}",
                    assets.terrain_map_dimensions(mid),
                    assets.has_terrain_map(mid)
                );
                let (mut some, mut none, mut placeholder) = (0u32, 0u32, 0u32);
                let mut none_list = Vec::new();
                for dy in -4..=4 {
                    for dx in -4..=4 {
                        let (x, y) = (cx + dx, cy + dy);
                        match assets.query_tile(mid, x, y) {
                            Some(col) => {
                                some += 1;
                                if col.land.is_placeholder() {
                                    placeholder += 1;
                                }
                                if dx.abs() <= 1 && dy.abs() <= 1 {
                                    let statics: Vec<(u16, i8, u8, u64)> = col
                                        .statics
                                        .iter()
                                        .map(|s| (s.item_id, s.z, s.height, s.flags))
                                        .collect();
                                    eprintln!(
                                        "[real-rpx] {name} map={mid} ({x},{y}) Some land(id={},z={},flags={:#x},placeholder={}) statics(id,z,h,flags)={:x?} walkable={:?}",
                                        col.land.terrain_id,
                                        col.land.z,
                                        col.land.flags,
                                        col.land.is_placeholder(),
                                        statics,
                                        AssetManager::resolve_walkable_surfaces(&col)
                                    );
                                }
                            }
                            None => {
                                none += 1;
                                none_list.push((x, y));
                            }
                        }
                    }
                }
                eprintln!(
                    "[real-rpx] {name} map={mid}: Some={some} None={none} placeholder={placeholder} None格位數={} 首個缺格={:?}",
                    none_list.len(),
                    none_list.first()
                );
                // 中心格相鄰八向步進（過道 z=10 檢查；缺塊走安全回退）
                for z in [0i8, 10, 20] {
                    for (dx, dy) in [
                        (-1, -1),
                        (0, -1),
                        (1, -1),
                        (-1, 0),
                        (1, 0),
                        (-1, 1),
                        (0, 1),
                        (1, 1),
                    ] {
                        eprintln!(
                            "[real-rpx] {name} map={mid} step z={z} ({cx},{cy})->({},{}) = {:?}",
                            cx + dx,
                            cy + dy,
                            assets.can_move_step(mid, cx, cy, z, cx + dx, cy + dy)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_archway_wall_without_impassable_is_passable() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // 模擬 Malas (1006, 519) 建築拱門：item 369 (0x0171) 僅有 WALL (0x10) 而無 IMPASSABLE (0x40)
        let archway = StaticTileSample {
            item_id: 0x0171,
            z: -50,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | 0x4000,
        };
        let second_floor = StaticTileSample {
            item_id: 0x0501,
            z: -30,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let solid_wall = StaticTileSample {
            item_id: 0x015E,
            z: -50,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE | 0x2000 | 0x4000,
        };
        let mut terrain = MemoryTerrain::new().with_flat_map(3, 32, 32, 0);
        terrain = terrain
            .with_tile(
                3,
                17,
                19,
                TileColumn {
                    land: placeholder(),
                    statics: vec![second_floor],
                },
            )
            .with_tile(
                3,
                16,
                19,
                TileColumn {
                    land: placeholder(),
                    statics: vec![second_floor, archway],
                },
            )
            .with_tile(
                3,
                15,
                19,
                TileColumn {
                    land: placeholder(),
                    statics: vec![second_floor],
                },
            )
            .with_tile(
                3,
                16,
                21,
                TileColumn {
                    land: placeholder(),
                    statics: vec![second_floor, solid_wall],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        // 一樓 z=-55 應可穿過拱門 (17,19) -> (16,19) -> (15,19) 進出建築物
        assert_eq!(
            assets.can_move_step(3, 17, 19, -55, 16, 19),
            Some(MoveStepResolution { new_z: -55 })
        );
        assert_eq!(
            assets.can_move_step(3, 16, 19, -55, 15, 19),
            Some(MoveStepResolution { new_z: -55 })
        );
        // 實心牆體 (帶 IMPASSABLE) 仍應阻擋
        assert!(assets.can_move_step(3, 17, 21, -55, 16, 21).is_none());
    }

    #[test]
    fn test_real_world_assets_luna_1007_519_archway_passable() {
        let map_path = PathBuf::from("data/world-map.rpx");
        let pt_path = PathBuf::from("data/physics-traits.rpx");
        if !map_path.exists() || !pt_path.exists() {
            println!("真實資源檔不存在，跳過實檔驗證測試");
            return;
        }
        let assets = AssetManager::load_world_assets(&map_path, Some(pt_path.as_path()))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");

        // Malas (map_id=3) 新月／Luna 城 (1007, 519)：來源 UOP 實測 land z=-50
        // （id=0x447/0x443，auditor 已 source-level 交叉驗證），舊期望 -55 屬幻象高度。
        // 1. 從 (1007, 519, -50) 往西穿過一樓大門拱門 (1006, 519) 進入室內 (1005, 519) 並可往回走出
        assert_eq!(
            assets.can_move_step(3, 1007, 519, -50, 1006, 519),
            Some(MoveStepResolution { new_z: -50 })
        );
        assert_eq!(
            assets.can_move_step(3, 1006, 519, -50, 1005, 519),
            Some(MoveStepResolution { new_z: -50 })
        );
        assert_eq!(
            assets.can_move_step(3, 1005, 519, -50, 1006, 519),
            Some(MoveStepResolution { new_z: -50 })
        );
        assert_eq!(
            assets.can_move_step(3, 1006, 519, -50, 1007, 519),
            Some(MoveStepResolution { new_z: -50 })
        );

        // 2. 從 (1007, 519, -50) 往東經台階走出建築物 (1008..1012, 519)
        assert_eq!(
            assets.can_move_step(3, 1007, 519, -50, 1008, 519),
            Some(MoveStepResolution { new_z: -50 })
        );
        assert_eq!(
            assets.can_move_step(3, 1008, 519, -50, 1009, 519),
            Some(MoveStepResolution { new_z: -50 })
        );
        assert_eq!(
            assets.can_move_step(3, 1009, 519, -50, 1010, 519),
            Some(MoveStepResolution { new_z: -53 })
        );

        // 3. 鄰近實心牆柱 (1006, 521) 仍應維持阻擋
        assert!(assets.can_move_step(3, 1007, 521, -50, 1006, 521).is_none());

        // 4. 二樓 (1005, 519, -30) 穿過二樓拱門 (1004, 519) 進入二樓室內
        assert_eq!(
            assets.can_move_step(3, 1005, 519, -30, 1004, 519),
            Some(MoveStepResolution { new_z: -30 })
        );
        assert_eq!(
            assets.can_move_step(3, 1004, 519, -30, 1003, 519),
            Some(MoveStepResolution { new_z: -30 })
        );
    }

    #[test]
    fn test_placeholder_ground_z_inference_and_reject_z_correction() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let wall_z15 = || StaticTileSample {
            item_id: 13,
            z: 15,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let roof_z35 = || StaticTileSample {
            item_id: 1475,
            z: 35,
            height: 3,
            hue: 0,
            flags: tile_flags::ROOF,
        };
        let low_lintel_z25 = || StaticTileSample {
            item_id: 0x00D1,
            z: 25,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 30, 30, 0);
        // (9, 10) 為貼地 z=15 的牆壁；(10, 10) 為佔位地表（僅上方 z=35 屋簷）；(11, 10) 為佔位空地
        terrain = terrain
            .with_tile(
                0,
                9,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![wall_z15()],
                },
            )
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![roof_z35()],
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: Vec::new(),
                },
            )
            // (20, 10) 為非佔位真實地表 z=0，緊鄰 (19, 10) z=15 牆壁：不應覆蓋真實地表高度
            .with_tile(
                0,
                19,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![wall_z15()],
                },
            )
            // (10, 11) 為佔位地表且自身有低拱楣 z=25，淨空不足以升至 z=15，應維持 z=0
            .with_tile(
                0,
                10,
                11,
                TileColumn {
                    land: placeholder(),
                    statics: vec![low_lintel_z25()],
                },
            );

        let assets = AssetManager::from_memory_terrain(terrain);

        // 1. 從空地 (11, 10, z=0) 步入 (10, 10) 時，依相鄰牆基 z=15 自動對齊地面高度
        assert_eq!(
            assets.can_move_step(0, 11, 10, 0, 10, 10),
            Some(MoveStepResolution { new_z: 15 })
        );
        // 2. 出生／重登於 (10, 10) 時應對齊至 z=15 而非地下 z=0
        assert_eq!(assets.resolve_spawn_z(0, 10, 10, 0), 15);
        // 3. 若伺服器原本 cur_z=0 且撞牆 (9, 10)，resolve_reject_z 應校正為 15
        assert!(assets.can_move_step(0, 10, 10, 0, 9, 10).is_none());
        assert_eq!(assets.resolve_reject_z(0, 10, 10, 0, 9, 10), 15);
        // 4. 真實地表（非佔位）不應受相鄰牆基覆蓋
        assert_eq!(
            assets.can_move_step(0, 21, 10, 0, 20, 10),
            Some(MoveStepResolution { new_z: 0 })
        );
        assert_eq!(assets.resolve_reject_z(0, 20, 10, 0, 19, 10), 0);
        // 5. 具低拱楣之格點淨空不足，不應升至 z=15
        assert_eq!(assets.resolve_reject_z(0, 10, 11, 0, 9, 10), 0);
    }

    #[test]
    fn test_real_world_assets_britain_1360_1777_1782_house_entry_and_reject_z() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("應成功載入真實世界資產");

        for map_id in [0u8, 1u8] {
            // 1. 步入 (1360, 1777) 與 (1360, 1782) 時對齊房屋地面基準 z=15，避免落入地下 z=0
            // 真實 land z=15（id=0x3FFA/0x3FF9）；z=0 出發距地面 15 格必須拒絕，
            // 由實地高度 z=15 出發則對齊至 z=15。
            assert!(
                assets.can_move_step(map_id, 1361, 1777, 0, 1360, 1777).is_none(),
                "map={map_id} 由 z=0 步入 (1360, 1777) 應被拒絕（地面 z=15）"
            );
            assert!(
                assets.can_move_step(map_id, 1361, 1782, 0, 1360, 1782).is_none(),
                "map={map_id} 由 z=0 步入 (1360, 1782) 應被拒絕（地面 z=15）"
            );
            assert_eq!(
                assets.can_move_step(map_id, 1361, 1777, 15, 1360, 1777),
                Some(MoveStepResolution { new_z: 15 }),
                "map={map_id} 由 z=15 步入 (1360, 1777) 應對齊至 z=15"
            );
            assert_eq!(
                assets.can_move_step(map_id, 1361, 1782, 15, 1360, 1782),
                Some(MoveStepResolution { new_z: 15 }),
                "map={map_id} 由 z=15 步入 (1360, 1782) 應對齊至 z=15"
            );
            assert_eq!(assets.resolve_spawn_z(map_id, 1360, 1777, 0), 15);
            assert_eq!(assets.resolve_spawn_z(map_id, 1360, 1782, 0), 15);

            // 2. 撞擊東牆 (1359, 1777) / (1359, 1782) 仍阻擋，且回彈高度校正為 15（不會把客戶端壓回 z=0）
            assert!(
                assets
                    .can_move_step(map_id, 1360, 1777, 15, 1359, 1777)
                    .is_none()
            );
            assert_eq!(
                assets.resolve_reject_z(map_id, 1360, 1777, 0, 1359, 1777),
                15
            );
            assert_eq!(
                assets.resolve_reject_z(map_id, 1360, 1782, 0, 1359, 1782),
                15
            );

            // 3. 沿東側屋簷走到門口 (1359, 1778) 進入屋內並可正常上樓梯 (1354, 1782)
            let entry_path = [
                (1360, 1782),
                (1360, 1781),
                (1360, 1780),
                (1360, 1779),
                (1360, 1778),
                (1359, 1778),
                (1358, 1778),
                (1357, 1778),
                (1356, 1778),
                (1355, 1778),
                (1354, 1778),
            ];
            let mut z = 15i8;
            for w in entry_path.windows(2) {
                let res = assets.can_move_step(map_id, w[0].0, w[0].1, z, w[1].0, w[1].1);
                assert_eq!(
                    res,
                    Some(MoveStepResolution { new_z: 15 }),
                    "map={map_id} 從 {:?} 進入 {:?} 應維持 z=15",
                    w[0],
                    w[1]
                );
                if let Some(step) = res {
                    z = step.new_z;
                }
            }
        }
    }

    #[test]
    fn test_real_world_assets_cross_chunk_blocks_map0_no_missing() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }

        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("載入真實世界地圖資源應成功");

        // 驗證原日誌中所有跨越 64 KiB chunk 邊界的 Felucca (map=0) 座標均可完整讀取，無區塊缺失
        let reported_coords = [
            (904, 871),
            (1031, 2022),
            (1030, 2023),
            (4471, 1160),
            (1376, 1953),
            (1632, 2528),
            (4328, 1382),
        ];
        for (x, y) in reported_coords {
            let col = assets.query_tile(0, x, y);
            assert!(
                col.is_some(),
                "map=0 跨 chunk 座標 ({x}, {y}) 不應再出現區塊資料缺失"
            );
        }

        // 驗證 Map 0 全量所有 offset + 192 > 65536 的跨 chunk 區塊均可正確取樣與讀取 MapBlock
        let world_map = assets
            .load_world_map(map_path)
            .expect("從快取取得 WorldMap 應成功");
        let (width, height) = world_map.map_dimensions(0).expect("應有 Map 0 尺寸");
        let blocks_x = u32::from(width / 8);
        let blocks_y = u32::from(height / 8);
        let mut cross_boundary_checked = 0usize;
        for bx in 0..blocks_x {
            for by in 0..blocks_y {
                let bid = bx * blocks_y + by;
                let entry = world_map
                    .get_link_entry(bid)
                    .expect("Map 0 區塊應存在於鏈接表");
                let offset = entry.offset_in_chunk;
                if usize::from(offset) + MAP_LAND_BLOCK_BYTES > MAP_CHUNK_STREAM_SIZE as usize {
                    let wx = (bx * 8) as i32;
                    let wy = (by * 8) as i32;
                    assert!(
                        assets.query_tile(0, wx, wy).is_some(),
                        "Map 0 跨頁區塊 bid={bid} ({wx}, {wy}) offset={offset} 查詢失敗",
                    );
                    if cross_boundary_checked < 16 {
                        assert!(
                            world_map.get_block(bid).is_ok(),
                            "WorldMap::get_block 應能讀取跨頁區塊 bid={bid}"
                        );
                    }
                    cross_boundary_checked += 1;
                }
            }
        }
        assert!(
            cross_boundary_checked > 0,
            "真實資料集應包含跨 64 KiB chunk 邊界之區塊"
        );
    }

    #[test]
    fn test_world_map_chunk_lru_cache_hits_bounds_and_clear() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }

        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("載入真實世界地圖資源應成功");

        // 查詢包含跨 chunk 的熱點格點，應將對應 chunk 載入 LRU 快取
        let hot_coords = [(904, 871), (1031, 2022), (1495, 1629)];
        for _ in 0..500 {
            for &(x, y) in &hot_coords {
                assert!(assets.query_tile(0, x, y).is_some());
            }
        }
        let cached = assets.terrain_chunk_cache_len();
        assert!(
            cached >= 3 && cached <= WORLD_MAP_CHUNK_CACHE_CAPACITY,
            "熱點查詢後快取筆數異常: {cached}"
        );

        // 連續掃描超過容量上限的不同 chunk，驗證 LRU 容量嚴格受限不無限膨脹
        for bx in (0..896).step_by(2) {
            let _ = assets.query_tile(0, bx * 8, 0);
            let _ = assets.query_tile(0, bx * 8, 2048);
        }
        assert!(
            assets.terrain_chunk_cache_len() <= WORLD_MAP_CHUNK_CACHE_CAPACITY,
            "LRU 快取應嚴格受限於容量上限 {}",
            WORLD_MAP_CHUNK_CACHE_CAPACITY
        );

        // 驗證 clear_cache 會一併清空 chunk LRU 快取
        assets.clear_cache();
        assert_eq!(assets.terrain_chunk_cache_len(), 0);
    }

    #[test]
    fn test_britain_door_and_castle_gate_do_not_lift_to_roof_or_tower() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("應成功載入真實世界地圖資源");

        // (1471, 1696) 門前於 z=0/5/10/15 遭門扇阻擋回彈時，絕不可被 (1471, 1695) z=20 牆楣彈上屋頂
        for cur_z in [0i8, 5, 10, 15] {
            let rej = assets.resolve_reject_z(0, 1471, 1696, cur_z, 1471, 1695);
            assert!(
                rej < 18,
                "門前 (1471, 1696, z={cur_z}) 回彈不應彈上屋頂 z={rej}"
            );
        }

        // (1511,1648)/(1511,1647) 的真實 land z=20（id=0x77/0x43C）：經城門時應對齊實地 z=20，
        // 但**不得**再被抬升到城樓高度（z=40+）。
        let s1 = assets
            .can_move_step(0, 1511, 1649, 10, 1511, 1648)
            .expect("應可步入 (1511, 1648)");
        assert_eq!(s1.new_z, 20, "(1511, 1648) 應對齊真實地面 z=20");
        let s2 = assets
            .can_move_step(0, 1511, 1648, s1.new_z, 1511, 1647)
            .expect("應可步入 (1511, 1647)");
        assert_eq!(s2.new_z, 20, "(1511, 1647) 應維持 z=20");
        let s3 = assets
            .can_move_step(0, 1511, 1647, s2.new_z, 1511, 1646)
            .expect("應可步入 (1511, 1646)");
        assert_eq!(s3.new_z, 20, "(1511, 1646) 應維持 z=20，不得跳上城樓 z=40");
        for z in [s1.new_z, s2.new_z, s3.new_z] {
            assert!(z < 40, "城門步進不得被抬升至城樓高度，實得 z={z}");
        }
    }

    #[test]
    fn test_trammel_1511_1645_castle_gate_never_lifts_to_tower_and_stairs_work() {
        // 1. 合成雙層結構（鏡射 Trammel B 城城門 (1511, 1645) 上方 z=40 城樓地板）
        //    與正常階梯斜坡上樓路徑驗證
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let tower_floor = |z: i8| StaticTileSample {
            item_id: 0x0519,
            z,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let stair = |z: i8, height: u8| StaticTileSample {
            item_id: 0x0736,
            z,
            height,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BRIDGE,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(1, 32, 32, 0);
        // (10, 10) 門外空地 -> (10, 11) 門洞（僅上方 z=40 城樓） -> (10, 12) 門內空地
        // (12, 10) 樓梯起點 z=24 -> (12, 11) 階梯 z=30 (top=33) -> (12, 12) 階梯 z=35 (top=37) -> (12, 13) 城樓 z=40
        for (x, y, statics) in [
            (10u16, 10u16, Vec::new()),
            (10, 11, vec![tower_floor(40)]),
            (10, 12, Vec::new()),
            (12, 10, Vec::new()),
            (12, 11, vec![stair(28, 6)]), // top = 31
            (12, 12, vec![stair(34, 6)]), // top = 37
            (12, 13, vec![tower_floor(40)]),
        ] {
            terrain = terrain.with_tile(
                1,
                x,
                y,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let synth = AssetManager::from_memory_terrain(terrain);

        // 底層 z=24（與 z=40 淨空剛好 16）走過門洞與門內空地，維持 z=24，絕不吸上城樓 z=40
        assert_eq!(
            synth.can_move_step(1, 10, 10, 24, 10, 11),
            Some(MoveStepResolution { new_z: 24 })
        );
        assert_eq!(
            synth.can_move_step(1, 10, 11, 24, 10, 12),
            Some(MoveStepResolution { new_z: 24 })
        );
        assert_eq!(
            synth.can_move_step(1, 10, 12, 24, 10, 11),
            Some(MoveStepResolution { new_z: 24 })
        );

        // 底層 z=25／27（距離 z=40 僅 15／13，淨空不足 16）走入純水平城樓地板下方，絕不可瞬移上 z=40
        for low_z in [25i8, 27] {
            if let Some(res) = synth.can_move_step(1, 10, 10, low_z, 10, 11) {
                assert!(
                    res.new_z < 40,
                    "底層 z={low_z} 步入門洞不應被吸上城樓 z={}",
                    res.new_z
                );
            }
        }

        // 城樓上 z=40 本身可正常行走
        assert_eq!(
            synth.can_move_step(1, 12, 13, 40, 12, 13),
            Some(MoveStepResolution { new_z: 40 })
        );

        // 正常階梯斜坡上樓：z=24 -> 31 -> 37 -> 40 順暢登樓
        let st1 = synth
            .can_move_step(1, 12, 10, 24, 12, 11)
            .expect("應可踏上第一階樓梯");
        assert_eq!(st1.new_z, 31);
        let st2 = synth
            .can_move_step(1, 12, 11, st1.new_z, 12, 12)
            .expect("應可踏上第二階樓梯");
        assert_eq!(st2.new_z, 37);
        let st3 = synth
            .can_move_step(1, 12, 12, st2.new_z, 12, 13)
            .expect("應可從階梯頂端順暢踏上 z=40 城樓");
        assert_eq!(st3.new_z, 40);

        // 2. 真實 world-map.rpx 驗證：Trammel (map=1) Britain 城堡門口 (1511, 1645)
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("應成功載入真實世界地圖資源");

        // 真實 land z=20（map1 id=0x43C/0x43B）：以實地高度步經城門應可通行且維持 z=20，
        // 不得被切上城樓 z=40；z=0（地面下 20 格）必須拒絕。
        assert!(
            assets
                .can_move_step(1, 1511, 1646, 0, 1511, 1645)
                .is_none(),
            "map=1 由 z=0 步入 (1511, 1645) 應被拒絕（地面 z=20）"
        );
        let s_in = assets
            .can_move_step(1, 1511, 1646, 20, 1511, 1645)
            .expect("以實地 z=20 步入 (1511, 1645) 應可通行");
        assert_eq!(s_in.new_z, 20, "map=1 (1511, 1646)->(1511, 1645) 不得切上城樓");
        let s_north = assets
            .can_move_step(1, 1511, 1635, 20, 1511, 1636)
            .expect("北側空地以 z=20 步入城門門洞 (1511, 1636) 應可通行");
        assert_eq!(
            s_north.new_z, 20,
            "map=1 (1511, 1635)->(1511, 1636) 不得被鄰接城樓拉升"
        );

        // z=25/27 於 (1511, 1646)->(1511, 1645) 或 (1511, 1635) 均不得瞬移至 z=40 城樓
        for elevated_z in [25i8, 27] {
            if let Some(res) = assets.can_move_step(1, 1511, 1646, elevated_z, 1511, 1645) {
                assert!(
                    res.new_z < 40,
                    "map=1 (1511, 1645) 於 z={elevated_z} 不得切上城樓 z={}",
                    res.new_z
                );
            }
            if let Some(res) = assets.can_move_step(1, 1511, 1635, elevated_z, 1511, 1636) {
                assert!(
                    res.new_z < 40,
                    "map=1 (1511, 1636) 於 z={elevated_z} 不得切上城樓 z={}",
                    res.new_z
                );
            }
        }

        // 已位於城樓上 z=40 時，(1511, 1646)->(1511, 1645)->(1511, 1644) 仍可正常行走
        let t1 = assets
            .can_move_step(1, 1511, 1646, 40, 1511, 1645)
            .expect("城樓上 z=40 應可正常行走至 (1511, 1645)");
        assert_eq!(t1.new_z, 40);
        let t2 = assets
            .can_move_step(1, 1511, 1645, 40, 1511, 1644)
            .expect("城樓上 z=40 應可正常行走至 (1511, 1644)");
        assert_eq!(t2.new_z, 40);
    }

    #[test]
    fn test_britain_sewer_route_1497_1644_solid_wall_blocks_and_aligns_reject_z() {
        // 1. 合成測試：佔位地表實心高台石牆 (z=20, h=20) 與帶一樓靜態地板之雙層牆體
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let solid_wall_20 = StaticTileSample {
            item_id: 0x00C9,
            z: 20,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let ground_floor_0 = StaticTileSample {
            item_id: 0x051A,
            z: 0,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let tower_floor_40 = StaticTileSample {
            item_id: 0x051A,
            z: 40,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(1, 32, 32, 0);
        for (x, y, statics) in [
            (10u16, 10u16, Vec::new()),
            (9, 10, vec![solid_wall_20, tower_floor_40]),
            (11, 10, vec![ground_floor_0, solid_wall_20]),
        ] {
            terrain = terrain.with_tile(
                1,
                x,
                y,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let synth = AssetManager::from_memory_terrain(terrain);

        // 高台實心石牆絕不放行低高度穿牆，且撞牆回彈高度對齊牆基 z=20
        for z in [0i8, 4, 10, 15, 19, 20] {
            assert!(
                synth.can_move_step(1, 10, 10, z, 9, 10).is_none(),
                "z={z} 不應穿入佔位地表高台實心石牆 (9, 10)"
            );
        }
        for z in [0i8, 4, 10, 15, 19] {
            assert_eq!(
                synth.resolve_reject_z(1, 10, 10, z, 9, 10),
                20,
                "z={z} 撞擊高台石牆回彈應對齊牆基 z=20"
            );
        }
        // 帶有一樓靜態地板的雙層結構，一樓角色於 z=0 仍可正常通行
        assert_eq!(
            synth.can_move_step(1, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "具真實一樓地板的雙層結構不應誤擋一樓通行"
        );

        // 2. 真實 world-map.rpx 驗證：Felucca (map=0) 與 Trammel (map=1) (1497, 1644) 周邊
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("應成功載入真實世界地圖資源");

        for map_id in [0u8, 1u8] {
            for z in [0i8, 4, 10, 15, 19, 20] {
                assert!(
                    assets
                        .can_move_step(map_id, 1498, 1644, z, 1497, 1644)
                        .is_none(),
                    "map={map_id} z={z} 不應穿入實心城牆 (1497, 1644)"
                );
                assert!(
                    assets
                        .can_move_step(map_id, 1497, 1642, z, 1497, 1643)
                        .is_none(),
                    "map={map_id} z={z} 不應穿入實心城牆 (1497, 1643)"
                );
                assert!(
                    assets
                        .can_move_step(map_id, 1496, 1644, z, 1497, 1644)
                        .is_none(),
                    "map={map_id} z={z} 不應從西側穿入實心城牆 (1497, 1644)"
                );
            }
            for z in [0i8, 4, 10, 15, 19] {
                assert_eq!(
                    assets.resolve_reject_z(map_id, 1498, 1644, z, 1497, 1644),
                    20,
                    "map={map_id} (1498, 1644) z={z} 撞牆回彈應對齊牆基 z=20"
                );
                assert_eq!(
                    assets.resolve_reject_z(map_id, 1497, 1642, z, 1497, 1643),
                    20,
                    "map={map_id} (1497, 1642) z={z} 撞牆回彈應對齊牆基 z=20"
                );
            }
        }

        // 3. 驗證 Trammel (map=1) 繞行前往下水道入口平台 (1491, 1644) 路線全程暢通且不掉地下／不切上城樓
        for start_z in [10i8, 20] {
            let mut cur_x = 1511;
            let mut cur_y = 1645;
            let mut cur_z = start_z;
            for next_y in (1642..1645).rev() {
                let res = assets
                    .can_move_step(1, cur_x, cur_y, cur_z, cur_x, next_y)
                    .unwrap_or_else(|| {
                        panic!("start_z={start_z} 北行至 ({cur_x}, {next_y}) 不應受阻")
                    });
                assert!(
                    res.new_z != 0 && res.new_z != 4 && res.new_z < 40,
                    "start_z={start_z} ({cur_x}, {next_y}) 高度異常 z={}",
                    res.new_z
                );
                cur_y = next_y;
                cur_z = res.new_z;
            }
            for next_x in (1496..1511).rev() {
                let res = assets
                    .can_move_step(1, cur_x, cur_y, cur_z, next_x, cur_y)
                    .unwrap_or_else(|| {
                        panic!("start_z={start_z} 西行至 ({next_x}, {cur_y}) 不應受阻")
                    });
                assert!(
                    res.new_z != 0 && res.new_z != 4 && res.new_z < 40,
                    "start_z={start_z} ({next_x}, {cur_y}) 高度異常 z={}",
                    res.new_z
                );
                cur_x = next_x;
                cur_z = res.new_z;
            }
            for next_y in 1643..=1644 {
                let res = assets
                    .can_move_step(1, cur_x, cur_y, cur_z, cur_x, next_y)
                    .unwrap_or_else(|| {
                        panic!("start_z={start_z} 南行至 ({cur_x}, {next_y}) 不應受阻")
                    });
                assert!(
                    res.new_z != 0 && res.new_z != 4 && res.new_z < 40,
                    "start_z={start_z} ({cur_x}, {next_y}) 高度異常 z={}",
                    res.new_z
                );
                cur_y = next_y;
                cur_z = res.new_z;
            }
            for next_x in (1491..1496).rev() {
                let res = assets
                    .can_move_step(1, cur_x, cur_y, cur_z, next_x, cur_y)
                    .unwrap_or_else(|| {
                        panic!("start_z={start_z} 西行至 ({next_x}, {cur_y}) 不應受阻")
                    });
                assert!(
                    res.new_z != 0 && res.new_z != 4 && res.new_z < 40,
                    "start_z={start_z} ({next_x}, {cur_y}) 高度異常 z={}",
                    res.new_z
                );
                cur_x = next_x;
                cur_z = res.new_z;
            }
        }
    }

    #[test]
    fn test_britain_1443_1660_and_1445_1668_no_fall_to_basement_and_stairs_work() {
        // 1. 合成雙層（一樓 z=10 + 地下室 z=-10）建築驗證
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let basement_floor = StaticTileSample {
            item_id: 0x04B6,
            z: -10,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::BACKGROUND,
        };
        let railing_10 = StaticTileSample {
            item_id: 0x08BD,
            z: 10,
            height: 5,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let wall_base_m11 = StaticTileSample {
            item_id: 0x0034,
            z: -11,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let wall_first_10 = StaticTileSample {
            item_id: 0x0034,
            z: 10,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let roof_36 = StaticTileSample {
            item_id: 0x05CF,
            z: 36,
            height: 3,
            hue: 0,
            flags: tile_flags::ROOF,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(1, 32, 32, 0);
        for (x, y, statics) in [
            (10u16, 10u16, vec![basement_floor]),
            (11, 10, vec![basement_floor]),
            (11, 11, vec![basement_floor, railing_10]),
            (10, 12, vec![roof_36]),
            (10, 13, vec![basement_floor, wall_base_m11, wall_first_10]),
            (11, 13, vec![basement_floor, wall_base_m11]),
            (10, 14, Vec::new()),
        ] {
            terrain = terrain.with_tile(
                1,
                x,
                y,
                TileColumn {
                    land: placeholder(),
                    statics,
                },
            );
        }
        let synth = AssetManager::from_memory_terrain(terrain);

        // 一樓 z=10 走過具地下室地板的格點維持 z=10；地下室 z=-10 走過維持 z=-10
        assert_eq!(
            synth.can_move_step(1, 10, 10, 10, 11, 10),
            Some(MoveStepResolution { new_z: 10 })
        );
        assert_eq!(
            synth.can_move_step(1, 10, 10, -10, 11, 10),
            Some(MoveStepResolution { new_z: -10 })
        );
        // 撞擊一樓護欄不可越欄摔落 20 格至地下室 -10
        assert!(
            synth.can_move_step(1, 10, 10, 10, 11, 11).is_none(),
            "一樓 z=10 撞擊護欄不得墜落至地下室 -10"
        );
        // 玄關空地鄰接地下室地板 -10 與雙層牆 (-11 / +10)：z=0 與 z=10 皆不會被下吸至負高度
        assert_eq!(
            synth.can_move_step(1, 10, 14, 0, 10, 12),
            Some(MoveStepResolution { new_z: 10 })
        );
        assert_eq!(
            synth.can_move_step(1, 10, 14, 10, 10, 12),
            Some(MoveStepResolution { new_z: 10 })
        );

        // 2. 真實 world-map.rpx 驗證：Felucca (map=0) 與 Trammel (map=1)
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path))
            .expect("應成功載入真實世界地圖資源");

        for map_id in [0u8, 1u8] {
            // (1443, 1660) 靠北牆橫行，全程維持一樓 z=10
            let north_corridor = [1442, 1443, 1444, 1445, 1446, 1447];
            for w in north_corridor.windows(2) {
                assert_eq!(
                    assets.can_move_step(map_id, w[0], 1660, 10, w[1], 1660),
                    Some(MoveStepResolution { new_z: 10 }),
                    "map={map_id} 靠北牆 ({}, 1660)->({}, 1660) 應維持一樓 z=10",
                    w[0],
                    w[1]
                );
            }
            assert!(
                assets
                    .can_move_step(map_id, 1443, 1660, 10, 1443, 1659)
                    .is_none(),
                "map={map_id} (1443, 1659) 北牆應阻擋通行"
            );
            assert_eq!(
                assets.resolve_reject_z(map_id, 1443, 1660, 10, 1443, 1659),
                10,
                "map={map_id} 撞北牆回彈不得掉入地下室"
            );

            // 一樓樓梯護欄 (1442, 1663) 不可墜落至地下室 -10
            assert!(
                assets
                    .can_move_step(map_id, 1443, 1663, 10, 1442, 1663)
                    .is_none(),
                "map={map_id} (1443, 1663, z=10)->(1442, 1663) 應被護欄阻擋而非掉入地下室"
            );

            // (1445, 1668) 開門進屋動線：門外至門內全程維持 z=10
            let door_entry = [1670, 1669, 1668, 1667, 1666];
            for w in door_entry.windows(2) {
                assert_eq!(
                    assets.can_move_step(map_id, 1445, w[0], 10, 1445, w[1]),
                    Some(MoveStepResolution { new_z: 10 }),
                    "map={map_id} 開門進屋 (1445, {})->(1445, {}) 應維持 z=10",
                    w[0],
                    w[1]
                );
            }
            // 門外南側樓梯正常上樓：z=0 -> 10 順暢抵達玄關門前 (1445, 1670)
            let mut porch_z = 0i8;
            for next_y in (1670..1674).rev() {
                let step = assets
                    .can_move_step(map_id, 1445, next_y + 1, porch_z, 1445, next_y)
                    .unwrap_or_else(|| panic!("map={map_id} 門外樓梯 (1445, {next_y}) 不應受阻"));
                porch_z = step.new_z;
            }
            assert_eq!(porch_z, 10, "map={map_id} 走上門外樓梯後應抵達 z=10");

            for low_z in [0i8, 5] {
                assert_eq!(
                    assets.can_move_step(map_id, 1444, 1671, low_z, 1444, 1670),
                    Some(MoveStepResolution { new_z: 10 }),
                    "map={map_id} 門外空地 (1444, 1670) z={low_z} 應對齊一樓 z=10"
                );
                assert_eq!(
                    assets.can_move_step(map_id, 1445, 1669, low_z, 1445, 1668),
                    Some(MoveStepResolution { new_z: 10 }),
                    "map={map_id} (1445, 1668) z={low_z} 不得掉入地下室"
                );
            }
            for cur_z in [0i8, 5, 10] {
                assert_eq!(
                    assets.resolve_reject_z(map_id, 1445, 1668, cur_z, 1444, 1669),
                    10,
                    "map={map_id} (1445, 1668) 撞南牆回彈於 z={cur_z} 應對齊 z=10"
                );
            }

            // 正常沿西側樓梯下至地下室再走回一樓
            let down_stairs = [
                (1442, 1660),
                (1441, 1660),
                (1441, 1661),
                (1441, 1662),
                (1441, 1663),
                (1441, 1664),
                (1441, 1665),
            ];
            let mut z = 10i8;
            for w in down_stairs.windows(2) {
                let step = assets
                    .can_move_step(map_id, w[0].0, w[0].1, z, w[1].0, w[1].1)
                    .unwrap_or_else(|| {
                        panic!(
                            "map={map_id} 下樓梯 {:?}->{:?} (z={z}) 不應受阻",
                            w[0], w[1]
                        )
                    });
                z = step.new_z;
            }
            assert_eq!(z, -10, "map={map_id} 下樓梯後應抵達地下室 z=-10");
            assert_eq!(
                assets.can_move_step(map_id, 1443, 1661, -10, 1443, 1660),
                Some(MoveStepResolution { new_z: -10 }),
                "map={map_id} 地下室地面 (1443, 1660) 應維持 z=-10"
            );

            for w in down_stairs.windows(2).rev() {
                let step = assets
                    .can_move_step(map_id, w[1].0, w[1].1, z, w[0].0, w[0].1)
                    .unwrap_or_else(|| {
                        panic!(
                            "map={map_id} 上樓梯 {:?}->{:?} (z={z}) 不應受阻",
                            w[1], w[0]
                        )
                    });
                z = step.new_z;
            }
            assert!(
                (9..=10).contains(&z),
                "map={map_id} 沿樓梯上樓後應回到一樓高度 (實際 z={z})"
            );
        }
    }

    /// Felucca Britain 碼頭 (1485,1745)：木板面 z=-2 應能自然走上北側石板地 z=0，
    /// 且不得被來源靜態底面（-3）拉入岸壁地底而遭 `0x21` 擋回。
    #[test]
    fn test_real_world_felucca_dock_1485_1745_board_to_stone_road() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path)).expect("load");

        // 碼頭木板與北側石板地各自落點高度
        assert_eq!(
            assets.resolve_spawn_z(0, 1485, 1745, 0),
            -2,
            "碼頭木板 (1485,1745) 應貼合木板面 z=-2"
        );
        // 真實 land z=-1（id=0x3E9）；舊期望 0 是幻象高度。
        assert_eq!(
            assets.resolve_spawn_z(0, 1485, 1744, 0),
            -1,
            "碼頭北側石板地 (1485,1744) 應貼合實地 z=-1"
        );
        // 木板 -> 石板：高度差 1，應可平滑通行並同步 new_z=-1（不可擋回）
        assert_eq!(
            assets.can_move_step(0, 1485, 1745, -2, 1485, 1744),
            Some(MoveStepResolution { new_z: -1 }),
            "碼頭木板 (1485,1745,-2) 應可走上石板地 (1485,1744,-1)"
        );
        // 反向由石板走回木板，落點吸附木板面 z=-2
        assert_eq!(
            assets.can_move_step(0, 1485, 1744, -1, 1485, 1745),
            Some(MoveStepResolution { new_z: -2 }),
            "石板地 (1485,1744,-1) 應可走回碼頭木板 (1485,1745,-2)"
        );
        // 沿木板向東維持木板面高度，不無故抬升
        assert_eq!(
            assets.can_move_step(0, 1485, 1745, -2, 1486, 1745),
            Some(MoveStepResolution { new_z: -2 }),
            "相鄰碼頭木板之間應維持 z=-2"
        );
        // (1462,1740) 在真實 land 下是**一般陸地**（id=0x3EB z=0，表面 [0]，無靜態物），
        // 不是舊資料裡的「貼海缺口」；三關卡一致放行才是正確語意。
        // （真實海域的「海面不可通行」防線改由
        //   `test_real_world_true_sea_tiles_rejected_by_all_three_checks` 以 105 格真水域覆蓋。）
        assert!(
            assets.is_land_standable_at(0, 1462, 1740, 0),
            "(1462,1740) 為真實陸地 z=0，應可站立"
        );
        assert!(
            crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, 1462, 1740, 0),
            "(1462,1740) 為真實陸地 z=0，應可生成"
        );
        assert_eq!(
            assets.can_move_step(0, 1463, 1740, 0, 1462, 1740),
            Some(MoveStepResolution { new_z: 0 }),
            "石板路 (1463,1740) 應可續行至同層陸地 (1462,1740)"
        );
        assert_eq!(
            assets.can_move_step(0, 1464, 1740, 0, 1463, 1740),
            Some(MoveStepResolution { new_z: 0 }),
            "內側陸地 (1463,1740) 應可通行"
        );
        assert_eq!(
            assets.can_move_step(0, 1462, 1740, 0, 1462, 1739),
            Some(MoveStepResolution { new_z: 0 }),
            "(1462,1739) 為同層陸地，應可前進"
        );
        // 真正的水體靜態仍不可踏入
        assert_eq!(
            assets.can_move_step(0, 1455, 1740, 0, 1454, 1740),
            None,
            "水體靜態 (1454,1740) 仍須阻擋，水域不可通行"
        );
    }

    /// Britain 碼頭外側純水面（僅 WET 水體靜態、無 Surface／Bridge 木板）不得讓陸地生物站立／生成，
    /// 且木桶等 IMPASSABLE 物件的垂直區間與角色站立空間重疊時必須阻擋，不得被當成可踏上表面。
    #[test]
    fn test_water_surface_and_barrel_impassable_block_land_movement() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // 木桶：可站立表面旗標 + 不可通行，高度 10
        let barrel = StaticTileSample {
            item_id: 0x0E7F,
            z: 0,
            height: 10,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::IMPASSABLE,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 16, 16, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![barrel],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        // 不可踏上木桶頂端；身體區間 [0,16) 與木桶 [0,10) 重疊 → 阻擋
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 10).is_none(),
            "木桶 IMPASSABLE 垂直重疊時不得踏上或穿越"
        );
        assert!(
            !assets.is_land_standable_at(0, 11, 10, 0),
            "木桶所在格不得視為陸地可站立表面"
        );
        assert!(
            assets.try_resolve_spawn_z(0, 11, 10, 0).is_none(),
            "木桶格不得解析出合法出生高度"
        );
        // 從木桶上方樓板（z>=10）通過時不應被低矮木桶阻擋（垂直區間不重疊）
        assert_eq!(
            assets.can_move_step(0, 10, 10, 16, 11, 10),
            Some(MoveStepResolution { new_z: 16 }),
            "站立高度 16 通過木桶上方應不受阻並維持原高度"
        );

        // 真實 Britain 碼頭外側水域 (map=1, 1441,1753)：僅 WET 水體靜態，陸地生物不可站立
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if map_path.exists() && traits_path.exists() {
            let real =
                AssetManager::load_world_assets(map_path, Some(traits_path)).expect("real load");
            assert!(
                !real.is_land_standable_at(1, 1441, 1753, -5),
                "Britain 碼頭外側純水面 (1441,1753) 不得讓陸地 NPC 站立／生成"
            );
        }
    }

    /// 有水的木桶（`SURFACE | WET`，無 `IMPASSABLE`）不得成為落腳表面，且其水面應阻擋站立空間。
    /// 共用裝飾阻擋（玩家與 NPC）：有水木桶與纜繩不可站立。
    #[test]
    fn test_shared_deco_obstacles_block_water_barrel_and_rope() {
        let assets =
            AssetManager::from_memory_terrain(MemoryTerrain::new().with_flat_map(0, 16, 16, 0));
        let mk = |x: i32, flags: u64, height: u8| DynamicObstacle {
            map_id: 0,
            x,
            y: 3,
            z: 0,
            height,
            flags,
            is_open: false,
        };
        assets.insert_deco_obstacle(mk(4, tile_flags::SURFACE | tile_flags::WET, 5));
        assets.insert_deco_obstacle(mk(5, tile_flags::IMPASSABLE, 2));
        assert!(assets.deco_blocks_at(0, 4, 3, 0), "有水木桶應阻擋");
        assert!(assets.deco_blocks_at(0, 5, 3, 0), "纜繩應阻擋");
        assert!(!assets.deco_blocks_at(0, 6, 3, 0));
    }

    #[test]
    fn test_water_barrel_wet_surface_is_not_walkable_and_blocks() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let water_barrel = StaticTileSample {
            item_id: 0x0E7F,
            z: 0,
            height: 5,
            hue: 0,
            flags: tile_flags::SURFACE | tile_flags::WET,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 16, 16, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![water_barrel],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 10).is_none(),
            "有水木桶的水面不得被當成可站立表面而抬高／落腳"
        );
        assert!(
            !assets.is_land_standable_at(0, 11, 10, 0),
            "有水木桶所在格不得視為陸地可站立表面"
        );

        // 與裝飾靜態物（statics.cfg → DynamicObstacle）共用的旗標判定
        let barrel_obstacle = DynamicObstacle {
            map_id: 0,
            x: 11,
            y: 10,
            z: 0,
            height: 5,
            flags: tile_flags::SURFACE | tile_flags::WET,
            is_open: false,
        };
        assert!(barrel_obstacle.blocks_at(0), "有水木桶應阻擋同層站立");
        assert!(
            !barrel_obstacle.blocks_at(PLAYER_HEIGHT),
            "站在木桶上方樓板時不應被低矮木桶阻擋"
        );
    }

    /// 纜繩等不可通行裝飾靜態物（`IMPASSABLE`）須依垂直區間阻擋，不得被踏成落點表面；
    /// 純平面地板（`SURFACE` 且高度 0）則維持可通行。
    #[test]
    fn test_coiled_rope_impassable_deco_obstacle_blocks_standing() {
        let rope = DynamicObstacle {
            map_id: 1,
            x: 1447,
            y: 1765,
            z: -2,
            height: 2,
            flags: tile_flags::IMPASSABLE,
            is_open: false,
        };
        assert!(rope.blocks_at(-2), "纜繩 IMPASSABLE 應阻擋同層站立");
        assert!(
            rope.blocks_at(-1),
            "腳底仍低於纜繩頂端（z=0）時應維持阻擋"
        );
        assert!(
            !rope.blocks_at(0),
            "站立高度達纜繩頂端後不應再被阻擋"
        );

        let flat_floor = DynamicObstacle {
            map_id: 1,
            x: 1447,
            y: 1765,
            z: -2,
            height: 0,
            flags: tile_flags::SURFACE | tile_flags::IMPASSABLE,
            is_open: false,
        };
        assert!(
            !flat_floor.blocks_at(-2),
            "純可站立平面地板即使帶 IMPASSABLE 也不阻擋"
        );
    }

    /// R3 真實地圖回歸：Britain 碼頭外側 (1436,1748,z=0) 與二樓回聲高度
    /// (1432,1751,z=10) 皆位於開放海域上，三關卡必須一致拒絕。
    ///
    /// 這兩格是「無高度界線的建築證據」最容易漏放的位置：附近房舍的二樓牆面與屋簷
    /// 曾在半徑 2 內被當成岸上憑證，把外海空白格洗成可站立陸地。改用
    /// [`AssetManager::placeholder_has_ground_building`] 的高度界線後，
    /// 只有底緣落在海平面與落腳處一個身高之間的牆基才算證據。
    #[test]
    fn test_real_world_britain_dock_open_sea_tiles_are_rejected_by_all_three_checks() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path)).expect("load");

        // (1436,1748,z=0)：碼頭北側外海空白格 → 三關卡皆須拒絕
        for map_id in [0u8, 1] {
            let (x, y, z) = (1436u16, 1748u16, 0i8);
            assert!(
                !assets.is_land_standable_at(map_id, x, y, z),
                "map {map_id} ({x}, {y}, {z}) 開放海域格不得被判定為可站立陸地"
            );
            assert!(
                !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, map_id, x, y, z),
                "map {map_id} ({x}, {y}, {z}) 開放海域格不得生成 NPC"
            );
            assert!(
                assets
                    .can_move_step(
                        map_id,
                        i32::from(x),
                        i32::from(y) - 1,
                        z,
                        i32::from(x),
                        i32::from(y)
                    )
                    .is_none(),
                "map {map_id} ({x}, {y}, {z}) 相鄰格不得步入該開放海域格"
            );
        }
        // (1432,1751,z=10)：懸空回聲高度（無鄰近同層鋪面支撐的 fallback echo）也不得站立
        for map_id in [0u8, 1] {
            assert!(
                !assets.is_land_standable_at(map_id, 1432, 1751, 10),
                "map {map_id} (1432, 1751, 10) 空中回聲高度不得被判定為可站立陸地"
            );
        }
        // 對照組：同地圖的乾燥陸地仍須維持可站立／可生成，避免高估誤殺。
        // 高度改用**實地高度**：(1470,1600) land z=20（id=0x3EC）、(1485,1744) land z=-1。
        for (x, y, z) in [(1470u16, 1600u16, 20i8), (1485, 1744, -1)] {
            assert!(
                assets.is_land_standable_at(0, x, y, z),
                "Felucca ({x}, {y}, z={z}) 乾燥陸地應維持可站立"
            );
            assert!(
                crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, x, y, z),
                "Felucca ({x}, {y}, z={z}) 乾燥陸地應維持可生成"
            );
        }
    }

    /// R-A 真實海域防線（新 RPX 之後 `dock_open_sea` 那組座標已證實是陸地，
    /// 海面防線因此失去覆蓋）。此測試自行掃描 Felucca 近岸，取「land z <= -5、
    /// 四鄰皆為水、無任何靜態物」的真實水域格，要求三關卡一致拒絕。
    /// 掃不到任何水域格即失敗——避免防線在零覆蓋下靜默通過。
    #[test]
    fn test_real_world_true_sea_tiles_rejected_by_all_three_checks() {
        let map_path = Path::new("data/world-map.rpx");
        let traits_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(traits_path)).expect("load");

        let is_open_water = |x: i32, y: i32| -> Option<i8> {
            let col = assets.query_tile(0, x, y)?;
            if col.land.is_placeholder() || !col.statics.is_empty() || i32::from(col.land.z) > -5 {
                return None;
            }
            for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                let n = assets.query_tile(0, x + dx, y + dy)?;
                if n.land.is_placeholder() || i32::from(n.land.z) > -5 || !n.statics.is_empty() {
                    return None;
                }
            }
            Some(col.land.z)
        };

        let mut sea: Vec<(u16, u16, i8)> = Vec::new();
        for y in (1700..1800).step_by(4) {
            for x in (1380..1520).step_by(4) {
                if let Some(z) = is_open_water(i32::from(x), i32::from(y)) {
                    sea.push((x, y, z));
                }
            }
        }
        println!("真實水域格 {} 格，樣本 {:?}", sea.len(), &sea[..sea.len().min(3)]);
        assert!(
            sea.len() >= 5,
            "Felucca 近岸應存在真實水域格，實得 {} 格（防線不得在零覆蓋下通過）",
            sea.len()
        );

        for (x, y, z) in sea.iter().take(8) {
            assert!(
                !assets.is_land_standable_at(0, *x, *y, *z),
                "({x}, {y}, {z}) 真實水域格不得被判定為可站立陸地"
            );
            assert!(
                !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, *x, *y, *z),
                "({x}, {y}, {z}) 真實水域格不得生成 NPC（NPC 不得沉水）"
            );
            assert!(
                assets
                    .can_move_step(
                        0,
                        i32::from(*x),
                        i32::from(*y) - 1,
                        *z,
                        i32::from(*x),
                        i32::from(*y)
                    )
                    .is_none(),
                "({x}, {y}, {z}) 相鄰格不得「步行」步入真實水域格"
            );
        }
    }

    /// 空白佔位海岸判定：缺口附近「有沒有水」不再是唯一依據，還必須具備**同層、同高度**
    /// 的陸側證據（貼地牆基、同層可站立鋪面，或由缺口判定半徑內的同層建築直接豁免）。
    /// 兩條界線在此守住：
    /// 1. 高度界線（R3）：`z=20` 的二樓牆面不得替 2 格外的空白格背書——只有底緣介於
    ///    海平面與落腳處一個身高之間（[`Self::placeholder_has_ground_building`]）的牆基才算數。
    /// 2. 半徑界線（R4）：同一面貼地牆基在 2 格內屬岸上走道，3 格就必須自證清白。
    #[test]
    fn test_placeholder_sea_gap_requires_same_level_ground_evidence() {
        let water = StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET,
        };
        let land = LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // 同一組座標，唯一差別是牆體底緣高度：z=20 為二樓牆面，z=0 為貼地牆基。
        let build = |wall_z: i8| {
            // 模擬 `world-map.rpx`：整張地圖的 Land 層皆為全零佔位格，海面只靠水體靜態辨識
            let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
            for x in 0..32u16 {
                for y in 0..32u16 {
                    terrain = terrain.with_tile(
                        0,
                        x,
                        y,
                        TileColumn {
                            land,
                            statics: Vec::new(),
                        },
                    );
                }
            }
            let wall = StaticTileSample {
                item_id: 0x5A4,
                z: wall_z,
                height: 20,
                hue: 0,
                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
            };
            terrain
                // (16,16)：水在正北 3 格、建築在正北 2 格（半徑 2 內）
                .with_tile(
                    0,
                    16,
                    19,
                    TileColumn {
                        land,
                        statics: vec![water],
                    },
                )
                .with_tile(
                    0,
                    16,
                    14,
                    TileColumn {
                        land,
                        statics: vec![wall],
                    },
                )
                // (10,10)：水在正北 4 格、建築在正北 2 格（恰在豁免半徑邊界上）
                .with_tile(
                    0,
                    10,
                    14,
                    TileColumn {
                        land,
                        statics: vec![water],
                    },
                )
                .with_tile(
                    0,
                    10,
                    8,
                    TileColumn {
                        land,
                        statics: vec![wall],
                    },
                )
                // (20,10)：水在正北 4 格、建築在正北 3 格（超出豁免半徑 1 格）
                .with_tile(
                    0,
                    20,
                    14,
                    TileColumn {
                        land,
                        statics: vec![water],
                    },
                )
                .with_tile(
                    0,
                    20,
                    7,
                    TileColumn {
                        land,
                        statics: vec![wall],
                    },
                )
        };

        // 對照組：牆體在二樓（z=20）。底緣高於落腳處一個身高，不構成陸側證據 → 全部拒絕
        let upper = AssetManager::from_memory_terrain(build(20));
        assert!(
            !upper.is_land_standable_at(0, 16, 16, 0),
            "水體在 3 格內、只有二樓牆面的空白佔位格不得視為可站立陸地"
        );
        assert!(
            !upper.is_land_standable_at(0, 10, 10, 0),
            "二樓牆面不得替距水 4 格的海面缺口背書（高度界線 R3）"
        );

        // 實驗組：同一組座標，牆體貼地（z=0）→ 只有落在豁免半徑內的 (10,10) 可站立
        let ground = AssetManager::from_memory_terrain(build(0));
        assert!(
            ground.is_land_standable_at(0, 10, 10, 0),
            "距水 4 格且恰在 2 格內有同層貼地牆基的岸上走道應可站立（半徑界線 R4 內側）"
        );
        assert!(
            !ground.is_land_standable_at(0, 20, 10, 0),
            "同一面貼地牆基落在 3 格（超出豁免半徑 2）時不得背書（半徑界線 R4 外側）"
        );
        assert!(
            !ground.is_land_standable_at(0, 16, 16, 0),
            "水體在 3 格內時即使 2 格內有貼地牆基仍屬海面缺口"
        );
        // 三關卡同源：站立與生成對同一格必須同值
        for (x, y) in [(10u16, 10u16), (20, 10), (16, 16)] {
            assert_eq!(
                ground.is_land_standable_at(0, x, y, 0),
                crate::core::ecs::systems::spawner::is_spawn_tile_clear(&ground, 0, x, y, 0),
                "({x}, {y}) 的站立與生成判定必須同值"
            );
        }
    }

    /// R5：`dry_land_anchor_cache` 只加速、不得改變判定結果。
    ///
    /// 同一格的乾燥陸側證據會被每 tick 反覆查詢（NPC 巡檢、生成、移動驗證），因此以
    /// `(map_id, x, y, z)` 永久快取；世界地形在啟動後不可變，快取結果必須與首次計算
    /// 完全一致，且不同 `z` 高度各自獨立，不會互相污染。
    #[test]
    fn test_dry_land_anchor_cache_matches_fresh_computation() {
        let land = LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let water = StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET | tile_flags::IMPASSABLE,
        };
        let wall = StaticTileSample {
            item_id: 0x5A4,
            z: 0,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let build = || {
            let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
            for x in 0..32u16 {
                for y in 0..32u16 {
                    terrain = terrain.with_tile(
                        0,
                        x,
                        y,
                        TileColumn {
                            land,
                            statics: Vec::new(),
                        },
                    );
                }
            }
            terrain
                .with_tile(
                    0,
                    10,
                    14,
                    TileColumn {
                        land,
                        statics: vec![water],
                    },
                )
                .with_tile(
                    0,
                    10,
                    8,
                    TileColumn {
                        land,
                        statics: vec![wall],
                    },
                )
        };

        let cached = AssetManager::from_memory_terrain(build());
        let fresh = AssetManager::from_memory_terrain(build());
        for (x, y, z) in [(10i32, 10i32, 0i8), (20, 10, 0), (10, 10, -2)] {
            let column = cached.query_tile(0, x, y).expect("tile");
            let first = cached.placeholder_touches_dry_land(0, x, y, &column, z);
            // 第 2、3 次查詢命中 `dry_land_anchor_cache`，結果必須與首次完全相同
            for _ in 0..2 {
                assert_eq!(
                    cached.placeholder_touches_dry_land(0, x, y, &column, z),
                    first,
                    "({x}, {y}, {z}) 快取命中後的結果必須與首次計算一致"
                );
            }
            // 另一個全新管理器（冷快取）對同格同高應得到相同結論
            let fresh_column = fresh.query_tile(0, x, y).expect("tile");
            assert_eq!(
                fresh.placeholder_touches_dry_land(0, x, y, &fresh_column, z),
                first,
                "({x}, {y}, {z}) 冷快取計算結果必須與熱快取一致"
            );
        }
        // 同一格不同高度的判定彼此獨立：(10,9) 緊鄰貼地牆基（z=0）→ 有陸側證據；
        // 同一格在 z=-2 既非自身佔位地面高度，也不得沿用 z=0 的快取結果。
        let column = cached.query_tile(0, 10, 9).expect("tile");
        assert!(
            cached.placeholder_touches_dry_land(0, 10, 9, &column, 0),
            "(10,9,0) 1 格內有同層貼地牆基，應有陸側證據"
        );
        assert!(
            !cached.placeholder_touches_dry_land(0, 10, 9, &column, -2),
            "(10,9,-2) 高度不符自身佔位地面，不得沿用 z=0 的快取結果"
        );
    }

    /// 海岸空白佔位帶的收斂契約：貼海缺口（[`SEA_PROXIMITY_PROBE_RADIUS`]＝4 格內有水、
    /// 且無同層陸側證據）在**移動、站立、生成**三關卡一律拒絕；探測半徑外一律放行。
    /// 不得再出現「走得進去卻站不住」造成 NPC 來回彈跳的情形（R1/R6）。
    #[test]
    fn test_coastal_placeholder_strip_movement_and_standing_converge() {
        let land = LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let water = StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET,
        };
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        for x in 0..32u16 {
            for y in 0..32u16 {
                terrain = terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land,
                        statics: Vec::new(),
                    },
                );
            }
        }
        let terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land,
                statics: vec![water],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);

        // 貼海帶：水體在探測半徑 4 格內（y=11..=14）→ 三關卡一致拒絕
        for ty in 11u16..=14 {
            let standable = assets.is_land_standable_at(0, 10, ty, 0);
            let spawn_clear =
                crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, 10, ty, 0);
             let movable =
                 assets.can_move_step(0, 10, i32::from(ty) + 1, 0, 10, i32::from(ty)).is_some();
            assert!(
                !standable && !spawn_clear && !movable,
                "距海 {} 格的空白佔位格應一致拒絕（站立 {standable}／生成 {spawn_clear}／移動 {movable}）",
                ty - 10
            );
        }
        // 岸上帶：距海 5 格起（超出探測半徑）→ 三關卡一致放行，乾燥岸帶不應出現隱形紅線
        for ty in 15u16..=16 {
            let standable = assets.is_land_standable_at(0, 10, ty, 0);
            let spawn_clear =
                crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 0, 10, ty, 0);
            assert!(
                standable && spawn_clear,
                "距海 {} 格的乾燥佔位地面應可站立與生成",
                ty - 10
            );
            assert_eq!(
                assets.can_move_step(0, 10, i32::from(ty) + 1, 0, 10, i32::from(ty)),
                Some(MoveStepResolution { new_z: 0 }),
                "乾燥岸帶 (10, {}) -> (10, {}) 應可前進",
                ty + 1,
                ty
            );
        }
        // 真正的水體靜態仍不可踏入
        assert_eq!(
            assets.can_move_step(0, 10, 11, 0, 10, 10),
            None,
            "水體靜態 (10,10) 仍須阻擋，水域不可通行"
        );
    }

    /// 碼頭木板跨向緊貼建築（WALL／ROOF）的乾燥泥土岸邊交界時，即使水域仍在探測半徑內，
    /// 也必須放行；移除建築後，同樣被礁岩環繞且無陸側證據的佔位缺口仍須拒絕。
    #[test]
    fn test_plank_to_building_adjacent_dry_dirt_gap_is_walkable() {
        let placeholder = |statics: Vec<StaticTileSample>| TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics,
        };
        // 碼頭木板表面 = z 0、高度 0，與登船高度一致
        let plank = || StaticTileSample {
            item_id: 0x07CD,
            z: 0,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE,
        };
        let water = || StaticTileSample {
            item_id: 0x1796,
            z: -5,
            height: 0,
            hue: 0,
            flags: tile_flags::WET,
        };
        let building = || StaticTileSample {
            item_id: 0x0136,
            z: 0,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let rock = || StaticTileSample {
            item_id: 0x1797,
            z: 0,
            height: 0,
            hue: 0,
            flags: tile_flags::IMPASSABLE,
        };

        let build = |with_building: bool| {
            let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
            // 整片測試區皆為 world-map.rpx 全零佔位地表，避免平地預設值干擾判定
            for y in 6u16..=14 {
                for x in 6u16..=16 {
                    terrain = terrain.with_tile(0, x, y, placeholder(Vec::new()));
                }
            }
            terrain = terrain.with_tile(0, 10, 10, placeholder(vec![plank()]));
            terrain = terrain.with_tile(0, 11, 10, placeholder(Vec::new()));
            // 目標乾燥泥土 (11,10) 四周為礁岩；開放海水於 (13,11)，距離 2 格仍在探測半徑內
            for (bx, by) in [
                (11u16, 9u16),
                (12u16, 9u16),
                (12u16, 10u16),
                (10u16, 11u16),
                (11u16, 11u16),
                (12u16, 11u16),
            ] {
                terrain = terrain.with_tile(0, bx, by, placeholder(vec![rock()]));
            }
            terrain = terrain.with_tile(0, 13, 11, placeholder(vec![water()]));
            if with_building {
                // 貼地建築外牆座落於目標西北側 (10,9)，屬同層陸側證據
                terrain = terrain.with_tile(0, 10, 9, placeholder(vec![building()]));
            } else {
                terrain = terrain.with_tile(0, 10, 9, placeholder(vec![rock()]));
            }
            terrain
        };

        let assets = AssetManager::from_memory_terrain(build(true));
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "貼建築的乾燥泥土岸邊交界應可由碼頭木板跨上"
        );
        // 真正的海水格本身仍不可踏入
        assert!(
            assets.can_move_step(0, 11, 10, 0, 13, 11).is_none(),
            "開放海水 (13,11) 仍須阻擋"
        );

        // 對照：即使沒有貼地建築，只要仍具可站立鋪面／乾燥鄰格證據，跨步維持放行；
        // 真正被拒絕的是水域本身與木桶、纜繩等阻擋物（見上方海水斷言）。
        let no_building = AssetManager::from_memory_terrain(build(false));
        assert!(
            no_building
                .can_move_step(0, 10, 10, 0, 11, 10)
                .is_some(),
            "無實體阻擋物的乾燥岸邊仍可跨步"
        );
    }

    /// 佔位 Land（全零資料 z=0）不得在鄰近另有地面高度可供落腳時，把 NPC 直接沉到 z=0；
    /// 應選擇較接近原本高度的鄰格地面。
    #[test]
    fn test_spawn_does_not_sink_to_placeholder_land_z_without_explicit_surface() {
        let floor = |z: i8| StaticTileSample {
            item_id: 0x04A9,
            z,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE,
        };
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // (10,10) 為無任何靜態物的佔位空地；(10,11) 為 z=15 的石板地面。
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 16, 16, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                10,
                11,
                TileColumn {
                    land: placeholder(),
                    statics: vec![floor(15)],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        assert_eq!(
            assets.try_resolve_spawn_z(0, 10, 10, 15),
            Some(15),
            "應由鄰格地面推導合法落點，不得回退佔位 Land z=0（避免 NPC 沉地）"
        );
        assert_eq!(
            assets.resolve_spawn_z(0, 10, 10, 15),
            15,
            "登入／傳送落點不得被壓入地底"
        );
    }

    /// 貼地（base_z == 0）時，帶 WALL 的低矮牆帽即使同時帶 SURFACE 也不得成為
    /// 可踏表面，避免老鼠等小體型 NPC 沿牆帽爬上牆頂。
    #[test]
    fn test_ground_wall_surface_is_not_walkable_from_base_z_zero() {
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let wall_cap = StaticTileSample {
            item_id: 0x0136,
            z: 0,
            height: 4,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::SURFACE,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 16, 16, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![wall_cap],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 0 }),
            "牆帽 SURFACE 不得被當成可踏表面；貼地移動應維持 z=0 而非爬上 z=4"
        );
    }

    #[test]
    fn p3_steep_land_cliff_blocks_stepwise_climb() {
        // P3：真實 Land 單步攀升上限收斂至 MAX_LAND_STEP_UP(10)，陡崖不可逐格攀爬
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 12,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        terrain = terrain.with_tile(
            0,
            11,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 10,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 10).is_none(),
            "z=0 -> z=12 超過真實 Land 步高上限 10，不得攀爬"
        );
        assert_eq!(
            assets.can_move_step(0, 10, 11, 0, 11, 11),
            Some(MoveStepResolution { new_z: 10 }),
            "正常道路坡度 z=0 -> z=10 仍須可通行"
        );
    }

    #[test]
    fn p3_diagonal_corner_ledge_blocks_oblique_step() {
        // P3：對角步進須限制兩側正交鄰格與落點高差，避免沿崖角斜向攀爬
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain.with_tile(
            0,
            10,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 10,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 10, 11),
            Some(MoveStepResolution { new_z: 10 }),
            "正交登上 z=10 高台仍合法"
        );
        assert!(
            assets.can_move_step(0, 10, 10, 0, 11, 11).is_none(),
            "側格高台 z=10 與對角落點 z=0 落差超過角落門檻 8，斜向步進須拒絕"
        );
    }

    #[test]
    fn p3_bridge_and_slab_reference_base_z_not_bottom_edge() {
        // P3：橋樑／碼頭木板以可踏頂面為參考高度，避免走下木板被壓入板底
        let bridge = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0739,
                z: 10,
                height: 5,
                hue: 0,
                flags: tile_flags::BRIDGE | tile_flags::SURFACE,
            }],
        };
        assert_eq!(
            AssetManager::standing_static_base_z(&bridge, 12),
            Some(12),
            "橋板參考高度應為可踏頂面 12，而非板底 10"
        );

        // 純水平石板（非 BRIDGE）仍以下緣作為其坐落地面基準
        let slab = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0739,
                z: 10,
                height: 3,
                hue: 0,
                flags: tile_flags::SURFACE,
            }],
        };
        assert_eq!(
            AssetManager::standing_static_base_z(&slab, 13),
            Some(10),
            "石板參考地面應維持底緣 10"
        );
    }

    #[test]
    fn p6_small_animal_step_up_is_clamped_and_cannot_climb_ledge() {
        // P6：小型動物步高與身高不得大於人形，且不得爬上人形可跨的低矮台階
        assert!(MoveBody::SMALL_ANIMAL.height < MoveBody::PLAYER.height);
        assert!(MoveBody::SMALL_ANIMAL.max_step_up < MoveBody::PLAYER.max_step_up);

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 7,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);
        assert_eq!(
            assets.can_move_step(0, 10, 10, 0, 11, 10),
            Some(MoveStepResolution { new_z: 7 }),
            "人形步高 16 可跨上 z=7 台階"
        );
        assert!(
            assets
                .can_move_step_for_body(0, 10, 10, 0, 11, 10, MoveBody::SMALL_ANIMAL)
                .is_none(),
            "小型動物步高 6 不得跨上 z=7 台階（防止沿坡緣／矮牆攀升）"
        );
    }

    #[test]
    fn covetous_entrance_overhead_static_does_not_drop_land_to_bottom_layer() {
        // 模擬 Covetous 洞口多層場景：
        // - 來源格 (10, 11)：洞口前坡道 z=10
        // - 鄰格 (9, 10) / (11, 10) / (10, 9)：山體高層 z=23..33
        // - 洞口目標格 (10, 10)：
        //   1) 底層靜態地板 z=0（黑塊／洞底殘留地板）
        //   2) 洞口正確上層地表 z=8（真實 Land）
        //   3) 頭頂高層靜態拱頂 z=30（SURFACE，位於角色頭頂淨空上方）
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
        terrain = terrain
            .with_tile(
                0,
                10,
                11,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0005,
                        z: 10,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                9,
                10,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x022C,
                        z: 23,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x022C,
                        z: 23,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                10,
                9,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x022C,
                        z: 33,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0004,
                        z: 8,
                        flags: 0,
                    },
                    statics: vec![
                        StaticTileSample {
                            item_id: 0x053B,
                            z: 0,
                            height: 0,
                            hue: 0,
                            flags: tile_flags::SURFACE,
                        },
                        StaticTileSample {
                            item_id: 0x053B,
                            z: 30,
                            height: 0,
                            hue: 0,
                            flags: tile_flags::SURFACE,
                        },
                    ],
                },
            );

        let assets = AssetManager::from_memory_terrain(terrain);
        let step = assets.can_move_step_for_body(0, 10, 11, 10, 10, 10, MoveBody::PLAYER);
        assert_eq!(
            step,
            Some(MoveStepResolution { new_z: 8 }),
            "洞口格頭頂 z=30 靜態不得把 z=8 上層地表誤判為被覆蓋底層而掉入 z=0"
        );
    }

    #[test]
    fn tiledata_item_names_decode_and_smoke() {
        let min_len = LAND_SECTION_SIZE + ITEM_SECTION_SIZE;
        let mut raw = vec![0u8; min_len];
        let set_name = |buf: &mut [u8], iid: usize, bytes: &[u8]| {
            let grp = iid / 32;
            let idx = iid % 32;
            let off = LAND_SECTION_SIZE + grp * ITEM_GROUP_SIZE + 4 + idx * ITEM_ENTRY_SIZE;
            buf[off + 20] = 1; // height
            let copy_len = bytes.len().min(20);
            buf[off + 21..off + 21 + copy_len].copy_from_slice(&bytes[..copy_len]);
        };

        set_name(&mut raw, 0x09D0, b"  apple%s%  \0ignored");
        set_name(&mut raw, 0x09D1, b"   \0");
        set_name(&mut raw, 0x09D2, &[0xFF, 0xFE, 0x00]);

        let table = TileDataTable::from_raw_bytes(&raw).expect("synthetic tiledata should parse");
        assert_eq!(table.item_name(0x09D0), Some("apple%s%"));
        assert_eq!(table.item_name(0x09D1), None);
        assert_eq!(table.item_name(0x09D2), None);
        assert_eq!(table.item_name(0x0001), None);

        let real_path = std::env::var_os("UO_DIR")
            .map(|d| std::path::Path::new(&d).join("tiledata.mul"));
        if let Some(p) = real_path.as_ref().filter(|p| p.exists()) {
            let real_bytes = std::fs::read(p).expect("read real tiledata.mul");
            let real_table =
                TileDataTable::from_raw_bytes(&real_bytes).expect("parse real tiledata.mul");
            assert_eq!(real_table.item_name(0x09D0), Some("apple%s%"));
            let non_empty_count = (0..=u16::MAX)
                .filter(|&id| real_table.item_name(id).is_some())
                .count();
            assert!(non_empty_count > 0, "tiledata.mul 應包含至少一個非空物品名稱");
        }
    }
}
