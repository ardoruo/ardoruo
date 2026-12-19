//! 按大陸（Map / Facet）分層載入世界配置（建築物門、商店招牌、NPC、怪物、動物）。
//!
//! 固定目錄結構（根目錄預設為 [`WORLD_FACETS_ROOT_DIR`] = `"data/world"`）：
//! ```text
//! data/world/
//! ├── felucca/     # Map 0
//! ├── trammel/     # Map 1
//! ├── ilshenar/    # Map 2
//! ├── malas/       # Map 3
//! ├── tokuno/      # Map 4
//! └── ter_mur/     # Map 5
//!     ├── doors.cfg       # 建築物門（僅允許 Door）
//!     ├── signs.cfg       # 商店招牌（僅允許 Sign）
//!     ├── npcs.toml       # NPC 刷怪點（支援 enabled 開關）
//!     ├── monsters.toml   # 怪物刷怪點（支援 enabled 開關）
//!     └── animals.toml    # 動物刷怪點（支援 enabled 開關）
//! ```
//!
//! ## 安全防呆與校驗
//! - 大陸子目錄名稱嚴格由 [`MapFacet::ALL`] 白名單推導，杜絕任意路徑拼接。
//! - 每個檔案強制校驗所屬 `map_id` 與大陸一致：跨大陸誤植條目會記錄警告並安全略過。
//! - `doors.cfg` 僅允許 `DecoKind::Door`、`signs.cfg` 僅允許 `DecoKind::Sign`，
//!   混入其他類型（如公共月門、靜態裝飾或裸身 Banker）會記錄警告並安全略過。
//! - 任一大陸目錄或單一分類檔不存在、停用（`enabled = false`）或部分條目格式無效時，
//!   一律記錄結構化日誌並安全略過，絕不影響其餘大陸或引發 Panic。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use bevy_ecs::prelude::{Resource, World};
use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::core::asset_manager::AssetManager;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::spawner::{
    apply_spawn_definitions, load_spawn_definitions_for_facet,
};
use crate::core::ecs::systems::teleporter_triggers::apply_teleporter_triggers_from_toml;
use crate::core::map::{MapFacet, MapRegistry};
use crate::core::region::{
    MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind, RegionRules,
};
use crate::core::world_deco_loader::{
    DecoImportPolicy, DecoImportReport, import_decoration_cfg_with_policy,
    import_statics_cfg_to_index,
};

/// 各大陸世界配置根目錄預設路徑
pub const WORLD_FACETS_ROOT_DIR: &str = "data/world";
/// 全域參考資料根目錄預設路徑（藏寶座標、BodyTable、容器表、BOD、房屋元件等）
pub const WORLD_REFERENCE_ROOT_DIR: &str = "data/reference";

/// 建築物門設定檔名（ServUO `.cfg` 語法，僅允許 `Door`）
pub const FACET_DOORS_FILE: &str = "doors.cfg";
/// 商店招牌設定檔名（ServUO `.cfg` 語法，僅允許 `Sign`）
pub const FACET_SIGNS_FILE: &str = "signs.cfg";
/// 靜態裝飾物件設定檔名（ServUO `.cfg` 語法，僅允許 `Static`）
pub const FACET_STATICS_FILE: &str = "statics.cfg";
/// NPC 設定檔名（TOML 刷怪點語法）
pub const FACET_NPCS_FILE: &str = "npcs.toml";
/// 怪物設定檔名（TOML 刷怪點語法）
pub const FACET_MONSTERS_FILE: &str = "monsters.toml";
/// 動物設定檔名（TOML 刷怪點語法）
pub const FACET_ANIMALS_FILE: &str = "animals.toml";
/// 傳送觸發器設定檔名（TOML，對齊 `teleporter_triggers.rs`）
pub const FACET_TELEPORTERS_FILE: &str = "teleporters.toml";
/// 區域定義設定檔名（TOML，來自 ServUO `Regions.xml`）
pub const FACET_REGIONS_FILE: &str = "regions.toml";
/// 地標與傳送目錄設定檔名（TOML，來自 ServUO `Locations/*.xml`）
pub const FACET_LOCATIONS_FILE: &str = "locations.toml";
/// 採集資源點（採礦／伐木）設定檔名（TOML，來自 ServUO `HarvestLocs/*.cfg`）
pub const FACET_HARVEST_LOCS_FILE: &str = "harvest_locs.toml";

/// 按大陸分拆之世界配置分類（五大核心類別 + 補齊之擴充類別）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorldFacetCategory {
    /// 建築物門（Building Doors）
    Doors,
    /// 商店招牌（Shop Signs）
    Signs,
    /// 靜態世界裝飾（Static Decorations）
    Statics,
    /// NPC
    Npcs,
    /// 怪物（Monsters）
    Monsters,
    /// 動物（Animals）
    Animals,
    /// 傳送觸發器（Teleporters）
    Teleporters,
    /// 區域定義（Regions）
    Regions,
    /// 地標傳送點（Locations）
    Locations,
    /// 採集資源點（Harvest Locations）
    HarvestLocs,
}

impl WorldFacetCategory {
    /// 核心五類（維持既有載入與管理介面相容）
    pub const ALL: [Self; 5] = [
        Self::Doors,
        Self::Signs,
        Self::Npcs,
        Self::Monsters,
        Self::Animals,
    ];

    /// 完整十類（含靜態裝飾、傳送器、區域、地標、採集點）
    pub const ALL_EXTENDED: [Self; 10] = [
        Self::Doors,
        Self::Signs,
        Self::Statics,
        Self::Npcs,
        Self::Monsters,
        Self::Animals,
        Self::Teleporters,
        Self::Regions,
        Self::Locations,
        Self::HarvestLocs,
    ];

    /// 對應設定檔名
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Doors => FACET_DOORS_FILE,
            Self::Signs => FACET_SIGNS_FILE,
            Self::Statics => FACET_STATICS_FILE,
            Self::Npcs => FACET_NPCS_FILE,
            Self::Monsters => FACET_MONSTERS_FILE,
            Self::Animals => FACET_ANIMALS_FILE,
            Self::Teleporters => FACET_TELEPORTERS_FILE,
            Self::Regions => FACET_REGIONS_FILE,
            Self::Locations => FACET_LOCATIONS_FILE,
            Self::HarvestLocs => FACET_HARVEST_LOCS_FILE,
        }
    }

    /// 繁體中文顯示名稱（用於日誌與診斷回報）
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Doors => "建築物門",
            Self::Signs => "商店招牌",
            Self::Statics => "靜態裝飾",
            Self::Npcs => "NPC",
            Self::Monsters => "怪物",
            Self::Animals => "動物",
            Self::Teleporters => "傳送觸發器",
            Self::Regions => "區域定義",
            Self::Locations => "地標目錄",
            Self::HarvestLocs => "採集點",
        }
    }
}

fn default_true() -> bool {
    true
}

/// 區域矩形範圍
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FacetRegionRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 單一大陸區域定義（對齊 `data/world/<facet>/regions.toml`）
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FacetRegionEntry {
    pub name: String,
    pub region_type: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub guards_disabled: bool,
    #[serde(default)]
    pub rects: Vec<FacetRegionRect>,
    #[serde(default)]
    pub go_x: Option<i32>,
    #[serde(default)]
    pub go_y: Option<i32>,
    #[serde(default)]
    pub go_z: Option<i8>,
    #[serde(default)]
    pub music: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct FacetRegionsFile {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    map_id: Option<u8>,
    #[serde(default)]
    regions: Vec<FacetRegionEntry>,
}

/// ECS 資源：六大面區域定義目錄（由 `data/world/<facet>/regions.toml` 載入）
#[derive(Resource, Debug, Default, Clone)]
pub struct WorldRegionsCatalog {
    pub by_map: BTreeMap<u8, Vec<FacetRegionEntry>>,
}

/// 單一大陸地標條目（對齊 `data/world/<facet>/locations.toml`）
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FacetLocationEntry {
    pub category: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub z: i8,
}

#[derive(Debug, Default, Deserialize)]
struct FacetLocationsFile {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    map_id: Option<u8>,
    #[serde(default)]
    locations: Vec<FacetLocationEntry>,
}

/// ECS 資源：六大面地標目錄（由 `data/world/<facet>/locations.toml` 載入）
#[derive(Resource, Debug, Default, Clone)]
pub struct WorldLocationsCatalog {
    pub by_map: BTreeMap<u8, Vec<FacetLocationEntry>>,
}

impl WorldLocationsCatalog {
    /// 全六大面地標總數
    #[must_use]
    pub fn total_count(&self) -> usize {
        self.by_map.values().map(Vec::len).sum()
    }

    /// 依大陸與名稱（不分大小寫精確或前綴比對）查詢地標
    #[must_use]
    pub fn find_by_name(&self, map_id: u8, name: &str) -> Option<&FacetLocationEntry> {
        let needle = name.trim();
        if needle.is_empty() {
            return None;
        }
        let entries = self.by_map.get(&map_id)?;
        entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let lower = needle.to_ascii_lowercase();
                entries
                    .iter()
                    .find(|e| e.name.to_ascii_lowercase().contains(&lower))
            })
    }

    /// 跨全大陸搜尋名稱或分類包含關鍵字的地標（回傳 `(map_id, entry)`）
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<(u8, &FacetLocationEntry)> {
        let lower = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for (&map_id, entries) in &self.by_map {
            for entry in entries {
                if lower.is_empty()
                    || entry.name.to_ascii_lowercase().contains(&lower)
                    || entry.category.to_ascii_lowercase().contains(&lower)
                {
                    results.push((map_id, entry));
                    if results.len() >= limit {
                        return results;
                    }
                }
            }
        }
        results
    }
}

/// 採集點座標（採礦／伐木）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub struct HarvestCoord {
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Default, Deserialize)]
struct FacetHarvestFile {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    map_id: Option<u8>,
    #[serde(default)]
    mining: Vec<HarvestCoord>,
    #[serde(default)]
    lumber: Vec<HarvestCoord>,
}

/// 單一大陸採集點集合（含 O(1) 查詢雜湊索引）
#[derive(Debug, Default, Clone)]
pub struct FacetHarvestSet {
    pub mining: Vec<HarvestCoord>,
    pub lumber: Vec<HarvestCoord>,
    mining_index: HashSet<HarvestCoord>,
    lumber_index: HashSet<HarvestCoord>,
}

/// ECS 資源：六大面採礦與伐木座標目錄（由 `data/world/<facet>/harvest_locs.toml` 載入）
#[derive(Resource, Debug, Default, Clone)]
pub struct WorldHarvestCatalog {
    pub by_map: BTreeMap<u8, FacetHarvestSet>,
}

impl WorldHarvestCatalog {
    /// 判斷指定座標是否登記於 `harvest_locs.toml` 採礦資源點（O(1) 查詢）
    #[must_use]
    pub fn is_mining_coord(&self, map_id: u8, x: u16, y: u16) -> bool {
        self.by_map
            .get(&map_id)
            .is_some_and(|set| set.mining_index.contains(&HarvestCoord { x, y }))
    }

    /// 判斷指定座標是否登記於 `harvest_locs.toml` 伐木資源點（O(1) 查詢）
    #[must_use]
    pub fn is_lumber_coord(&self, map_id: u8, x: u16, y: u16) -> bool {
        self.by_map
            .get(&map_id)
            .is_some_and(|set| set.lumber_index.contains(&HarvestCoord { x, y }))
    }

    /// 全六大面採礦點總數
    #[must_use]
    pub fn total_mining(&self) -> usize {
        self.by_map.values().map(|set| set.mining.len()).sum()
    }

    /// 全六大面伐木點總數
    #[must_use]
    pub fn total_lumber(&self) -> usize {
        self.by_map.values().map(|set| set.lumber.len()).sum()
    }
}

/// 單一大陸之分類設定載入報告
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetLoadReport {
    /// 所屬大陸
    pub facet: MapFacet,
    /// 建築物門匯入統計
    pub doors: DecoImportReport,
    /// 商店招牌匯入統計
    pub signs: DecoImportReport,
    /// 靜態裝飾匯入統計（僅於顯式呼叫靜態載入時填入）
    pub statics: DecoImportReport,
    /// NPC 刷怪點實際建立數
    pub npcs_spawned: usize,
    /// 怪物刷怪點實際建立數
    pub monsters_spawned: usize,
    /// 動物刷怪點實際建立數
    pub animals_spawned: usize,
    /// 傳送觸發器新增註冊數
    pub teleporters_registered: usize,
    /// 區域定義載入數
    pub regions_loaded: usize,
    /// 地標目錄載入數
    pub locations_loaded: usize,
    /// 採集點載入數（採礦 + 伐木）
    pub harvest_locs_loaded: usize,
    /// 被停用的分類檔數（`enabled = false`）
    pub disabled_files: usize,
    /// 單筆被停用的刷怪點數
    pub disabled_spawners: usize,
    /// 設定問題與錯誤總數（含格式錯誤、跨大陸拒絕、類型拒絕、讀取失敗）
    pub issues: usize,
}

impl FacetLoadReport {
    #[must_use]
    fn new(facet: MapFacet) -> Self {
        Self {
            facet,
            doors: DecoImportReport::default(),
            signs: DecoImportReport::default(),
            statics: DecoImportReport::default(),
            npcs_spawned: 0,
            monsters_spawned: 0,
            animals_spawned: 0,
            teleporters_registered: 0,
            regions_loaded: 0,
            locations_loaded: 0,
            harvest_locs_loaded: 0,
            disabled_files: 0,
            disabled_spawners: 0,
            issues: 0,
        }
    }

    /// 此大陸實際載入的總項目數（門 + 招牌 + 靜態 + NPC/怪物/動物 + 傳送器 + 區域 + 地標 + 採集點）
    #[must_use]
    pub const fn total_loaded(&self) -> usize {
        self.doors.spawned
            + self.signs.spawned
            + self.statics.spawned
            + self.npcs_spawned
            + self.monsters_spawned
            + self.animals_spawned
            + self.teleporters_registered
            + self.regions_loaded
            + self.locations_loaded
            + self.harvest_locs_loaded
    }
}

/// 全六大面載入彙總報告（同時作為 ECS Resource 供執行期監控與測試查詢）
#[derive(Resource, Debug, Default, Clone, PartialEq, Eq)]
pub struct WorldFacetsLoadReport {
    /// 各大陸明細報告（依 `MapFacet::ALL` 順序）
    pub facets: Vec<FacetLoadReport>,
}

impl WorldFacetsLoadReport {
    /// 依大陸查詢明細報告
    #[must_use]
    pub fn for_facet(&self, facet: MapFacet) -> Option<&FacetLoadReport> {
        self.facets.iter().find(|r| r.facet == facet)
    }

    /// 全部大陸合計新增建築物門數
    #[must_use]
    pub fn total_doors(&self) -> usize {
        self.facets.iter().map(|r| r.doors.spawned).sum()
    }

    /// 全部大陸合計新增商店招牌數
    #[must_use]
    pub fn total_signs(&self) -> usize {
        self.facets.iter().map(|r| r.signs.spawned).sum()
    }

    /// 全部大陸合計新增靜態裝飾數
    #[must_use]
    pub fn total_statics(&self) -> usize {
        self.facets.iter().map(|r| r.statics.spawned).sum()
    }

    /// 全部大陸合計新增 NPC 刷怪點數
    #[must_use]
    pub fn total_npcs(&self) -> usize {
        self.facets.iter().map(|r| r.npcs_spawned).sum()
    }

    /// 全部大陸合計新增怪物刷怪點數
    #[must_use]
    pub fn total_monsters(&self) -> usize {
        self.facets.iter().map(|r| r.monsters_spawned).sum()
    }

    /// 全部大陸合計新增動物刷怪點數
    #[must_use]
    pub fn total_animals(&self) -> usize {
        self.facets.iter().map(|r| r.animals_spawned).sum()
    }

    /// 全部大陸合計新增傳送觸發器數
    #[must_use]
    pub fn total_teleporters(&self) -> usize {
        self.facets.iter().map(|r| r.teleporters_registered).sum()
    }

    /// 全部大陸合計載入區域定義數
    #[must_use]
    pub fn total_regions(&self) -> usize {
        self.facets.iter().map(|r| r.regions_loaded).sum()
    }

    /// 全部大陸合計載入地標目錄數
    #[must_use]
    pub fn total_locations(&self) -> usize {
        self.facets.iter().map(|r| r.locations_loaded).sum()
    }

    /// 全部大陸合計載入採集資源點數
    #[must_use]
    pub fn total_harvest_locs(&self) -> usize {
        self.facets.iter().map(|r| r.harvest_locs_loaded).sum()
    }

    /// 全部大陸合計設定問題與錯誤數
    #[must_use]
    pub fn total_issues(&self) -> usize {
        self.facets.iter().map(|r| r.issues).sum()
    }
}

/// 組合指定大陸與分類的設定檔路徑（以 `MapFacet::dir_name` 白名單建構）
#[must_use]
pub fn facet_category_path(
    root_dir: &Path,
    facet: MapFacet,
    category: WorldFacetCategory,
) -> PathBuf {
    root_dir.join(facet.dir_name()).join(category.file_name())
}

/// 載入全六大面（Felucca..=Ter Mur）的五類世界配置（冪等）
///
/// 若 `assets` 為 `None`，則略過需要地形高度對齊的 `doors.cfg` 與 `signs.cfg` 並記錄警告，
/// 但仍正常載入 `npcs.toml`、`monsters.toml` 與 `animals.toml` 刷怪點。
pub fn load_world_facets_from_dir(
    world: &mut World,
    assets: Option<&AssetManager>,
    root_dir: impl AsRef<Path>,
) -> WorldFacetsLoadReport {
    let root = root_dir.as_ref();
    let mut summary = WorldFacetsLoadReport::default();

    if !root.exists() {
        warn!("各大陸世界配置根目錄 {} 不存在，略過載入", root.display());
        return summary;
    }
    if !root.is_dir() {
        warn!("各大陸世界配置根路徑 {} 不是目錄，略過載入", root.display());
        return summary;
    }

    for facet in MapFacet::ALL {
        let report = load_single_facet_from_dir(world, assets, root, facet);
        summary.facets.push(report);
    }

    info!(
        "🗺️ 各大陸世界配置載入完成（{}）：門={}、招牌={}、靜態={}、NPC={}、怪物={}、動物={}、傳送={}、區域={}、地標={}、採集點={}、問題={}",
        root.display(),
        summary.total_doors(),
        summary.total_signs(),
        summary.total_statics(),
        summary.total_npcs(),
        summary.total_monsters(),
        summary.total_animals(),
        summary.total_teleporters(),
        summary.total_regions(),
        summary.total_locations(),
        summary.total_harvest_locs(),
        summary.total_issues()
    );

    world.insert_resource(summary.clone());
    summary
}

/// 載入單一大陸的五類世界配置（冪等，方便單獨大陸排查或測試）
pub fn load_single_facet_from_dir(
    world: &mut World,
    assets: Option<&AssetManager>,
    root_dir: impl AsRef<Path>,
    facet: MapFacet,
) -> FacetLoadReport {
    let root = root_dir.as_ref();
    let facet_dir = root.join(facet.dir_name());
    let mut report = FacetLoadReport::new(facet);

    if !facet_dir.exists() {
        debug!(
            "大陸 {} (Map {}) 設定目錄 {} 不存在，略過",
            facet.name(),
            facet.as_u8(),
            facet_dir.display()
        );
        return report;
    }
    if !facet_dir.is_dir() {
        warn!(
            "大陸 {} (Map {}) 設定路徑 {} 不是目錄，已略過",
            facet.name(),
            facet.as_u8(),
            facet_dir.display()
        );
        report.issues += 1;
        return report;
    }

    // 1. 建築物門（doors.cfg）、2. 商店招牌（signs.cfg）與 3. 靜態裝飾（statics.cfg -> WorldStaticsIndex 空間分塊索引）
    if let Some(asset_manager) = assets {
        report.doors = load_facet_deco_file(
            world,
            asset_manager,
            root,
            facet,
            WorldFacetCategory::Doors,
            DecoImportPolicy::doors_for_map(facet.as_u8()),
            &mut report.issues,
        );
        report.signs = load_facet_deco_file(
            world,
            asset_manager,
            root,
            facet,
            WorldFacetCategory::Signs,
            DecoImportPolicy::signs_for_map(facet.as_u8()),
            &mut report.issues,
        );
        let statics_path = facet_category_path(root, facet, WorldFacetCategory::Statics);
        if statics_path.exists() {
            match import_statics_cfg_to_index(
                world,
                asset_manager,
                &statics_path,
                Some(facet.as_u8()),
            ) {
                Ok(statics_report) => {
                    report.issues += statics_report.invalid_lines
                        + statics_report.rejected_maps
                        + statics_report.rejected_kinds;
                    report.statics = statics_report;
                }
                Err(err) => {
                    warn!(
                        "大陸 {} (Map {}) 靜態裝飾設定檔 {} 載入失敗：{}",
                        facet.name(),
                        facet.as_u8(),
                        statics_path.display(),
                        err
                    );
                    report.issues += 1;
                }
            }
        }
    } else {
        warn!(
            "資源管理器未注入，略過大陸 {} (Map {}) 之建築物門、商店招牌與靜態裝飾載入",
            facet.name(),
            facet.as_u8()
        );
    }

    // 3. 區域（regions.toml）需先於刷怪點載入，供刷怪區域與生態合理性檢核使用
    report.regions_loaded = load_facet_regions_file(world, root, facet, &mut report);

    // 4. NPC、5. 怪物、6. 動物（TOML 刷怪點）
    report.npcs_spawned =
        load_facet_spawn_file(world, root, facet, WorldFacetCategory::Npcs, &mut report);
    report.monsters_spawned = load_facet_spawn_file(
        world,
        root,
        facet,
        WorldFacetCategory::Monsters,
        &mut report,
    );
    report.animals_spawned =
        load_facet_spawn_file(world, root, facet, WorldFacetCategory::Animals, &mut report);

    // 7. 傳送觸發器（teleporters.toml）、8. 地標（locations.toml）、9. 採集點（harvest_locs.toml）
    report.teleporters_registered = load_facet_teleporters_file(world, root, facet, &mut report);
    report.locations_loaded = load_facet_locations_file(world, root, facet, &mut report);
    report.harvest_locs_loaded = load_facet_harvest_file(world, root, facet, &mut report);

    if report.total_loaded() > 0 || report.issues > 0 {
        info!(
            "大陸 {} (Map {}) 配置載入完成：門={}、招牌={}、靜態={}、NPC={}、怪物={}、動物={}、傳送={}、區域={}、地標={}、採集點={}、問題={}",
            facet.name(),
            facet.as_u8(),
            report.doors.spawned,
            report.signs.spawned,
            report.statics.spawned,
            report.npcs_spawned,
            report.monsters_spawned,
            report.animals_spawned,
            report.teleporters_registered,
            report.regions_loaded,
            report.locations_loaded,
            report.harvest_locs_loaded,
            report.issues
        );
    }

    report
}

/// 單獨載入指定大陸的靜態裝飾檔（`data/world/<facet>/statics.cfg`，冪等）
pub fn load_facet_statics_from_dir(
    world: &mut World,
    assets: &AssetManager,
    root_dir: impl AsRef<Path>,
    facet: MapFacet,
) -> DecoImportReport {
    let mut issues = 0usize;
    load_facet_deco_file(
        world,
        assets,
        root_dir.as_ref(),
        facet,
        WorldFacetCategory::Statics,
        DecoImportPolicy::statics_for_map(facet.as_u8()),
        &mut issues,
    )
}

fn load_facet_teleporters_file(
    world: &mut World,
    root: &Path,
    facet: MapFacet,
    facet_report: &mut FacetLoadReport,
) -> usize {
    let path = facet_category_path(root, facet, WorldFacetCategory::Teleporters);
    if !path.exists() {
        return 0;
    }
    match apply_teleporter_triggers_from_toml(world, &path) {
        Ok(outcome) => {
            for issue in &outcome.issues {
                warn!(
                    "大陸 {} (Map {}) 傳送觸發器設定問題（{}）：{}",
                    facet.name(),
                    facet.as_u8(),
                    path.display(),
                    issue
                );
            }
            facet_report.issues += outcome.issues.len();
            outcome.registered
        }
        Err(err) => {
            warn!(
                "大陸 {} (Map {}) 傳送觸發器設定檔 {} 載入失敗：{}",
                facet.name(),
                facet.as_u8(),
                path.display(),
                err
            );
            facet_report.issues += 1;
            0
        }
    }
}

fn load_facet_regions_file(
    world: &mut World,
    root: &Path,
    facet: MapFacet,
    facet_report: &mut FacetLoadReport,
) -> usize {
    let path = facet_category_path(root, facet, WorldFacetCategory::Regions);
    if !path.exists() {
        return 0;
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(err) => {
            warn!("讀取區域設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    let parsed: FacetRegionsFile = match toml::from_str(&content) {
        Ok(p) => p,
        Err(err) => {
            warn!("解析區域設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    if !parsed.enabled {
        facet_report.disabled_files += 1;
        return 0;
    }
    if let Some(file_map) = parsed.map_id
        && file_map != facet.as_u8()
    {
        warn!(
            "區域設定檔 {} map_id={} 與所屬大陸 {} 不符，已略過",
            path.display(),
            file_map,
            facet.name()
        );
        facet_report.issues += 1;
        return 0;
    }

    world.init_resource::<WorldRegionsCatalog>();
    world.init_resource::<RegionRegistryResource>();

    let mut added = 0usize;
    let mut to_register = Vec::new();
    {
        let mut catalog = world.resource_mut::<WorldRegionsCatalog>();
        let list = catalog.by_map.entry(facet.as_u8()).or_default();
        let existing: HashSet<String> = list.iter().map(|r| r.name.clone()).collect();
        for entry in parsed.regions {
            if !existing.contains(&entry.name) {
                to_register.push(entry.clone());
                list.push(entry);
                added += 1;
            }
        }
    }

    // 同步註冊至執行期 RegionRegistryResource，使守衛區、建屋、施法限制與進出提示全面生效
    if let Ok(region_facet) = RegionMapFacet::try_from(facet.as_u8()) {
        let mut reg_res = world.resource_mut::<RegionRegistryResource>();
        for entry in &to_register {
            if let Some(def) = build_region_definition(region_facet, facet.dir_name(), entry)
                && reg_res.0.get(def.id()).is_none()
                && let Err(err) = reg_res.0.register(def)
            {
                warn!(
                    "大陸 {} 區域 '{}' 註冊至 RegionRegistry 失敗：{}",
                    facet.name(),
                    entry.name,
                    err
                );
            }
        }
    }
    added
}

/// 將 ServUO `region_type` 與大陸別映射為執行期 [`RegionKind`] 與 [`RegionRules`]
///
/// - **Felucca (Map 0)**：維持 `GuardZone`（衛兵保護區，不設為安全區，保留 F 大陸原有規則）。
/// - **非 Felucca (Map 1~5)**：未停用守衛（`!guards_disabled`）之城鎮／守衛區域完整標記為 `SafeZone`。
/// - 若 ServUO 標記 `<guards disabled="true"/>`（如海盜島 Buccaneer's Den 或 Ilshenar 廢墟城鎮），
///   維持非安全／無衛兵狀態（`Wilderness`）。
fn classify_servuo_region_type(
    facet: RegionMapFacet,
    region_type: &str,
    guards_disabled: bool,
) -> (RegionKind, RegionRules) {
    match region_type {
        "GuardedRegion" | "TownRegion" | "NewMaginciaRegion" | "VerLorRegCity"
        | "SeaMarketRegion" | "TokunoDocksRegion" | "ApprenticeRegion" | "BlackthornCastle" => {
            if guards_disabled {
                (
                    RegionKind::Wilderness,
                    RegionRules::default_for_kind(RegionKind::Wilderness),
                )
            } else if facet == RegionMapFacet::Felucca {
                (
                    RegionKind::GuardZone,
                    RegionRules::default_for_kind(RegionKind::GuardZone),
                )
            } else {
                (
                    RegionKind::SafeZone,
                    RegionRules::default_for_kind(RegionKind::SafeZone),
                )
            }
        }
        "DungeonRegion"
        | "BlackthornDungeon"
        | "DoomGuardianRegion"
        | "TombOfKingsRegion"
        | "ToKBridgeRegion"
        | "TwistedWealdDesert"
        | "MondainRegion"
        | "ExploringDeepCreaturesRegion"
        | "Underwater" => (
            RegionKind::Dungeon,
            RegionRules::default_for_kind(RegionKind::Dungeon),
        ),
        "Jail" | "GreenAcres" => (
            RegionKind::SafeZone,
            RegionRules::default_for_kind(RegionKind::SafeZone),
        ),
        "NoTravelSpellsAllowed" => {
            let mut rules = RegionRules::default_for_kind(RegionKind::SafeZone);
            rules.spell_cast.allow_recall = false;
            rules.spell_cast.allow_gate_travel = false;
            rules.spell_cast.allow_mark = false;
            (RegionKind::SafeZone, rules)
        }
        _ => (
            RegionKind::Wilderness,
            RegionRules::default_for_kind(RegionKind::Wilderness),
        ),
    }
}

/// 將 `FacetRegionEntry` 轉換為已校驗邊界的 [`RegionDefinition`]（超界矩形安全裁切至地圖範圍）
fn build_region_definition(
    facet: RegionMapFacet,
    facet_dir: &str,
    entry: &FacetRegionEntry,
) -> Option<RegionDefinition> {
    let trimmed_name = entry.name.trim();
    if trimmed_name.is_empty() {
        return None;
    }
    let (map_w, map_h) = facet.dimensions();
    let max_valid_x = i32::from(map_w.saturating_sub(1));
    let max_valid_y = i32::from(map_h.saturating_sub(1));

    let mut bounds = Vec::with_capacity(entry.rects.len());
    for rect in &entry.rects {
        if rect.width <= 0 || rect.height <= 0 {
            continue;
        }
        let raw_min_x = rect.x;
        let raw_min_y = rect.y;
        let raw_max_x = rect.x.saturating_add(rect.width).saturating_sub(1);
        let raw_max_y = rect.y.saturating_add(rect.height).saturating_sub(1);
        if raw_max_x < 0 || raw_max_y < 0 || raw_min_x > max_valid_x || raw_min_y > max_valid_y {
            continue;
        }
        let clamped_min_x = raw_min_x.clamp(0, max_valid_x) as u16;
        let clamped_min_y = raw_min_y.clamp(0, max_valid_y) as u16;
        let clamped_max_x = raw_max_x.clamp(0, max_valid_x) as u16;
        let clamped_max_y = raw_max_y.clamp(0, max_valid_y) as u16;
        if let Ok(b) = MapBounds::new(clamped_min_x, clamped_min_y, clamped_max_x, clamped_max_y) {
            bounds.push(b);
        }
    }
    if bounds.is_empty() {
        return None;
    }

    let region_id = RegionId::new(format!("{facet_dir}:{trimmed_name}")).ok()?;
    let (kind, rules) =
        classify_servuo_region_type(facet, &entry.region_type, entry.guards_disabled);
    // 外層大範圍背景區域（NoHousingRegion / 泛用 Region）在 ServUO 中屬於父層或海島底圖，
    // 優先權應低於同 priority 的城鎮、安全區與地下城，避免遮蔽 New Haven / Jhelom 等城鎮。
    let effective_priority = if matches!(kind, RegionKind::Wilderness)
        && matches!(entry.region_type.as_str(), "NoHousingRegion" | "Region")
    {
        entry.priority.saturating_sub(10)
    } else {
        entry.priority
    };
    RegionDefinition::new(
        region_id,
        trimmed_name,
        facet,
        kind,
        effective_priority,
        bounds,
        rules,
    )
    .ok()
}

fn load_facet_locations_file(
    world: &mut World,
    root: &Path,
    facet: MapFacet,
    facet_report: &mut FacetLoadReport,
) -> usize {
    let path = facet_category_path(root, facet, WorldFacetCategory::Locations);
    if !path.exists() {
        return 0;
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(err) => {
            warn!("讀取地標設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    let parsed: FacetLocationsFile = match toml::from_str(&content) {
        Ok(p) => p,
        Err(err) => {
            warn!("解析地標設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    if !parsed.enabled {
        facet_report.disabled_files += 1;
        return 0;
    }
    if let Some(file_map) = parsed.map_id
        && file_map != facet.as_u8()
    {
        warn!(
            "地標設定檔 {} map_id={} 與所屬大陸 {} 不符，已略過",
            path.display(),
            file_map,
            facet.name()
        );
        facet_report.issues += 1;
        return 0;
    }

    let registry = MapRegistry::new();
    world.init_resource::<WorldLocationsCatalog>();
    let mut catalog = world.resource_mut::<WorldLocationsCatalog>();
    let list = catalog.by_map.entry(facet.as_u8()).or_default();
    let existing: HashSet<(String, String, i32, i32)> = list
        .iter()
        .map(|l| (l.category.clone(), l.name.clone(), l.x, l.y))
        .collect();
    let mut added = 0usize;
    for entry in parsed.locations {
        if let Err(err) = registry.validate_coord_by_index(facet.as_u8(), entry.x, entry.y) {
            warn!(
                "地標 '{}' ({}, {}) 座標無效（{}），已略過",
                entry.name, entry.x, entry.y, err
            );
            facet_report.issues += 1;
            continue;
        }
        let key = (entry.category.clone(), entry.name.clone(), entry.x, entry.y);
        if !existing.contains(&key) {
            list.push(entry);
            added += 1;
        }
    }
    added
}

fn load_facet_harvest_file(
    world: &mut World,
    root: &Path,
    facet: MapFacet,
    facet_report: &mut FacetLoadReport,
) -> usize {
    let path = facet_category_path(root, facet, WorldFacetCategory::HarvestLocs);
    if !path.exists() {
        return 0;
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(err) => {
            warn!("讀取採集點設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    let parsed: FacetHarvestFile = match toml::from_str(&content) {
        Ok(p) => p,
        Err(err) => {
            warn!("解析採集點設定檔 {} 失敗：{}", path.display(), err);
            facet_report.issues += 1;
            return 0;
        }
    };
    if !parsed.enabled {
        facet_report.disabled_files += 1;
        return 0;
    }
    if let Some(file_map) = parsed.map_id
        && file_map != facet.as_u8()
    {
        warn!(
            "採集點設定檔 {} map_id={} 與所屬大陸 {} 不符，已略過",
            path.display(),
            file_map,
            facet.name()
        );
        facet_report.issues += 1;
        return 0;
    }

    let registry = MapRegistry::new();
    world.init_resource::<WorldHarvestCatalog>();
    let mut catalog = world.resource_mut::<WorldHarvestCatalog>();
    let set = catalog.by_map.entry(facet.as_u8()).or_default();
    let mut added = 0usize;

    for coord in parsed.mining {
        if registry
            .validate_coord_by_index(facet.as_u8(), i32::from(coord.x), i32::from(coord.y))
            .is_err()
        {
            facet_report.issues += 1;
            continue;
        }
        if set.mining_index.insert(coord) {
            set.mining.push(coord);
            added += 1;
        }
    }
    for coord in parsed.lumber {
        if registry
            .validate_coord_by_index(facet.as_u8(), i32::from(coord.x), i32::from(coord.y))
            .is_err()
        {
            facet_report.issues += 1;
            continue;
        }
        if set.lumber_index.insert(coord) {
            set.lumber.push(coord);
            added += 1;
        }
    }
    added
}

fn load_facet_deco_file(
    world: &mut World,
    assets: &AssetManager,
    root: &Path,
    facet: MapFacet,
    category: WorldFacetCategory,
    policy: DecoImportPolicy,
    issues: &mut usize,
) -> DecoImportReport {
    let path = facet_category_path(root, facet, category);
    if !path.exists() {
        debug!(
            "大陸 {} (Map {}) {} 設定檔 {} 不存在，略過",
            facet.name(),
            facet.as_u8(),
            category.label(),
            path.display()
        );
        return DecoImportReport::default();
    }

    match import_decoration_cfg_with_policy(world, assets, &path, policy) {
        Ok(report) => {
            *issues += report.invalid_lines + report.rejected_maps + report.rejected_kinds;
            report
        }
        Err(err) => {
            warn!(
                "大陸 {} (Map {}) {} 設定檔 {} 載入失敗：{}",
                facet.name(),
                facet.as_u8(),
                category.label(),
                path.display(),
                err
            );
            *issues += 1;
            DecoImportReport::default()
        }
    }
}

fn load_facet_spawn_file(
    world: &mut World,
    root: &Path,
    facet: MapFacet,
    category: WorldFacetCategory,
    facet_report: &mut FacetLoadReport,
) -> usize {
    let path = facet_category_path(root, facet, category);
    if !path.exists() {
        debug!(
            "大陸 {} (Map {}) {} 設定檔 {} 不存在，略過",
            facet.name(),
            facet.as_u8(),
            category.label(),
            path.display()
        );
        return 0;
    }

    match load_spawn_definitions_for_facet(&path, Some(facet.as_u8())) {
        Ok(outcome) => {
            if outcome.file_disabled {
                facet_report.disabled_files += 1;
                info!(
                    "大陸 {} (Map {}) {} 設定檔 {} 已停用（enabled = false），略過",
                    facet.name(),
                    facet.as_u8(),
                    category.label(),
                    path.display()
                );
                return 0;
            }
            facet_report.disabled_spawners += outcome.disabled_entries;
            for issue in &outcome.issues {
                warn!(
                    "大陸 {} (Map {}) {} 設定問題（{}）：{}",
                    facet.name(),
                    facet.as_u8(),
                    category.label(),
                    path.display(),
                    issue
                );
            }
            facet_report.issues += outcome.issues.len();
            apply_spawn_definitions(world, &outcome.definitions)
        }
        Err(err) => {
            warn!(
                "大陸 {} (Map {}) {} 設定檔 {} 載入失敗：{}",
                facet.name(),
                facet.as_u8(),
                category.label(),
                path.display(),
                err
            );
            facet_report.issues += 1;
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::MemoryTerrain;
    use crate::core::ecs::systems::spawner::SpawnerComponent;
    use crate::core::ecs::systems::world_objects::DoorComponent;
    use crate::core::item_network::SignComponent;

    fn all_six_facets_memory_assets() -> std::sync::Arc<AssetManager> {
        let mem = MemoryTerrain::new()
            .with_flat_map(0, 7168, 4096, 5)
            .with_flat_map(1, 7168, 4096, 5)
            .with_flat_map(2, 2304, 1600, -10)
            .with_flat_map(3, 2560, 2048, -65)
            .with_flat_map(4, 1448, 1448, 25)
            .with_flat_map(5, 1280, 4096, -38);
        AssetManager::from_memory_terrain(mem)
    }

    /// Felucca 上界必須與 `STANDARD_MAP_SPECS` 一致（寬 7168、高 4096，合法上界 7167/4095）。
    ///
    /// 舊夾具誤用寬度 6144，使記憶體地形路徑在 x ∈ [6144, 7168) 被 `sample_tile`／`query_tile`
    /// 誤判越界；本測試同時對 `query_tile` 與 `can_move_step` 於兩端取樣點斷言，
    /// 確保兩個守衛對上界的判斷一致。
    #[test]
    fn felucca_upper_bound_matches_standard_map_spec() {
        let assets = all_six_facets_memory_assets();
        let (w, h) = crate::core::region::MapFacet::Felucca.dimensions();
        let (w_trammel, h_trammel) = crate::core::region::MapFacet::Trammel.dimensions();

        // 尺寸單一真相來源：region::MapFacet::dimensions()（標準 UO 地圖 7168 × 4096）
        assert_eq!(
            assets.terrain_map_dimensions(0),
            Some((w, h)),
            "Felucca 夾具尺寸須等於 MapFacet::dimensions()"
        );
        assert_eq!(
            assets.terrain_map_dimensions(1),
            Some((w_trammel, h_trammel)),
            "Trammel 夾具尺寸須等於 MapFacet::dimensions()"
        );

        let (w, h) = (w as i32, h as i32);

        // x 取樣點：w-1025、w-1024（舊夾具寬 6144 的關鍵誤判點）、w-1 為界內；w 為越界
        for x in [w - 1025, w - 1024, w - 1] {
            assert!(
                assets.query_tile(0, x, 0).is_some(),
                "x={x} 應在界內（query_tile）"
            );
            assert!(
                assets.can_move_step(0, x - 1, 0, 5, x, 0).is_some(),
                "x={x} 應可移動進入（can_move_step）"
            );
        }
        assert!(
            assets.query_tile(0, w, 0).is_none(),
            "x={w} 應越界（query_tile）"
        );
        assert!(
            assets.can_move_step(0, w - 1, 0, 5, w, 0).is_none(),
            "x={w} 應拒絕移動（can_move_step）"
        );

        // y 取樣點：h-1 為界內；h 為越界
        assert!(
            assets.query_tile(0, 0, h - 1).is_some(),
            "y={} 應在界內（query_tile）",
            h - 1
        );
        assert!(
            assets.can_move_step(0, 0, h - 2, 5, 0, h - 1).is_some(),
            "y={} 應可移動進入（can_move_step）",
            h - 1
        );
        assert!(
            assets.query_tile(0, 0, h).is_none(),
            "y={h} 應越界（query_tile）"
        );
        assert!(
            assets.can_move_step(0, 0, h - 1, 5, 0, h).is_none(),
            "y={h} 應拒絕移動（can_move_step）"
        );

        // 邊界一致：query_tile 與 can_move_step 在 x/y 兩軸的界內／界外判定相同
        // （注意 can_move_step 內部即呼叫 query_tile，此迴圈僅確保可移動路徑未放行越界格）
        let inside_x = [w - 1025, w - 1024, w - 1, w];
        for x in inside_x {
            let by_query = assets.query_tile(0, x, 0).is_some();
            let by_move = assets.can_move_step(0, x - 1, 0, 5, x, 0).is_some();
            assert_eq!(
                by_query, by_move,
                "x={x} 時 query_tile({by_query}) 與 can_move_step({by_move}) 判定不一致"
            );
        }
        for y in [h - 1, h] {
            let by_query = assets.query_tile(0, 0, y).is_some();
            let by_move = assets.can_move_step(0, 0, y - 1, 5, 0, y).is_some();
            assert_eq!(
                by_query, by_move,
                "y={y} 時 query_tile({by_query}) 與 can_move_step({by_move}) 判定不一致"
            );
        }
    }

    #[test]
    fn loads_real_data_world_all_six_facets_cleanly_and_idempotently() {
        let assets = all_six_facets_memory_assets();
        let mut world = World::new();

        let first =
            load_world_facets_from_dir(&mut world, Some(assets.as_ref()), WORLD_FACETS_ROOT_DIR);
        assert_eq!(first.facets.len(), MapFacet::COUNT);
        assert_eq!(
            first.total_issues(),
            0,
            "data/world/ 下所有大陸分類設定不應有任何語法或校驗問題"
        );

        let felucca = first
            .for_facet(MapFacet::Felucca)
            .expect("應有 Felucca 報告");
        assert!(felucca.doors.spawned >= 6, "Felucca 應載入建築物門");
        assert!(felucca.signs.spawned >= 8, "Felucca 應載入商店招牌");
        assert!(
            felucca.statics.spawned > 40_000,
            "Felucca 應全量載入靜態裝飾至空間索引"
        );
        assert!(felucca.npcs_spawned >= 9, "Felucca 應載入 NPC 刷怪點");
        assert!(felucca.monsters_spawned >= 12, "Felucca 應載入怪物刷怪點");
        assert!(felucca.animals_spawned >= 3, "Felucca 應載入動物刷怪點");
        assert!(
            felucca.teleporters_registered > 0,
            "Felucca 應載入傳送觸發器"
        );
        assert!(felucca.regions_loaded > 0, "Felucca 應載入區域定義");
        assert!(felucca.locations_loaded > 0, "Felucca 應載入地標目錄");
        assert!(felucca.harvest_locs_loaded > 0, "Felucca 應載入採集點座標");

        // 確認 ECS 實體、空間索引與執行期註冊表皆已就緒並生效
        assert!(world.query::<&DoorComponent>().iter(&world).count() >= felucca.doors.spawned);
        assert!(world.query::<&SignComponent>().iter(&world).count() >= felucca.signs.spawned);
        assert!(world.query::<&SpawnerComponent>().iter(&world).count() >= 24);
        assert!(world.get_resource::<WorldFacetsLoadReport>().is_some());

        let statics_index = world
            .get_resource::<crate::core::world_deco_loader::WorldStaticsIndex>()
            .expect("應建立 WorldStaticsIndex 資源");
        assert_eq!(statics_index.len(), first.total_statics());
        assert!(statics_index.len() > 90_000, "全六大面靜態裝飾應全量索引");
        let aoi_hits = statics_index.query_aoi(0, 5552, 1864, 4);
        assert!(
            aoi_hits
                .iter()
                .any(|item| item.item_id == 0x108F && item.x == 5552 && item.y == 1864),
            "Felucca (5552, 1864) 應可透過 AOI 查詢到靜態裝飾 0x108F"
        );

        let region_reg = world
            .get_resource::<RegionRegistryResource>()
            .expect("應同步註冊至 RegionRegistryResource");
        assert!(
            region_reg.0.len() >= 300,
            "全六大面區域應實際註冊至 RegionRegistry"
        );
        let moongate_region = region_reg
            .0
            .resolve_at(RegionMapFacet::Felucca, 1336, 1997)
            .expect("Britain Moongate 座標應命中已註冊之區域");
        assert_eq!(moongate_region.kind(), RegionKind::GuardZone);
        assert!(moongate_region.rules().is_guarded);

        let locations = world
            .get_resource::<WorldLocationsCatalog>()
            .expect("應建立 WorldLocationsCatalog");
        assert!(locations.total_count() >= 500);
        assert!(locations.find_by_name(0, "Britain").is_some());

        let harvest = world
            .get_resource::<WorldHarvestCatalog>()
            .expect("應建立 WorldHarvestCatalog");
        assert!(harvest.total_mining() > 0 && harvest.total_lumber() > 0);
        assert!(
            harvest.total_mining() + harvest.total_lumber() >= 20_000,
            "全六大面採礦與伐木座標合計應超過 20,000 筆"
        );
        assert!(
            harvest.is_mining_coord(0, 170, 1385),
            "Felucca 採礦點 (170, 1385) 應可 O(1) 命中"
        );

        // 重複載入應完全冪等
        let second =
            load_world_facets_from_dir(&mut world, Some(assets.as_ref()), WORLD_FACETS_ROOT_DIR);
        assert_eq!(second.total_doors(), 0);
        assert_eq!(second.total_signs(), 0);
        assert_eq!(second.total_statics(), 0);
        assert_eq!(second.total_npcs(), 0);
        assert_eq!(second.total_monsters(), 0);
        assert_eq!(second.total_animals(), 0);
        assert_eq!(second.total_teleporters(), 0);
        assert_eq!(second.total_regions(), 0);
        assert_eq!(second.total_locations(), 0);
        assert_eq!(second.total_harvest_locs(), 0);
        assert_eq!(second.total_issues(), 0);
    }

    #[test]
    fn enforces_facet_isolation_kind_filtering_and_disabled_switch() {
        let assets = all_six_facets_memory_assets();
        let dir = tempfile::tempdir().expect("建立臨時目錄");
        let trammel_dir = dir.path().join("trammel");
        std::fs::create_dir_all(&trammel_dir).expect("建立 trammel 目錄");

        // doors.cfg 混入 Sign、PublicMoongate 與跨大陸 Map 0 Door，皆應被攔截
        std::fs::write(
            trammel_dir.join(FACET_DOORS_FILE),
            "\
Map 1
Door 0x06A5 (1483, 1636, 0)
Sign 0x0E3A (1481, 1634, 0) \"誤植招牌\"
PublicMoongate (1336, 1997, 5)
Map 0
Door 0x06A5 (1487, 1636, 0)
",
        )
        .expect("寫入 doors.cfg");

        // npcs.toml 含一筆合法（省略 map_id 自動套用 1）、一筆跨大陸 map_id=0、一筆 enabled=false
        std::fs::write(
            trammel_dir.join(FACET_NPCS_FILE),
            r#"
enabled = true

[[spawners]]
spawn_id = "trammel_banker_ok"
x = 1479
y = 1618
[[spawners.entries]]
body_id = 400
name = "銀行員"

[[spawners]]
spawn_id = "trammel_wrong_map_npc"
map_id = 0
x = 1479
y = 1618
[[spawners.entries]]
body_id = 400
name = "跨大陸錯誤"

[[spawners]]
spawn_id = "trammel_disabled_npc"
enabled = false
x = 1480
y = 1618
[[spawners.entries]]
body_id = 400
name = "已停用"
"#,
        )
        .expect("寫入 npcs.toml");

        // monsters.toml 整份停用
        std::fs::write(
            trammel_dir.join(FACET_MONSTERS_FILE),
            r#"
enabled = false

[[spawners]]
spawn_id = "trammel_disabled_monster"
x = 1500
y = 1500
[[spawners.entries]]
body_id = 51
name = "骷髏"
"#,
        )
        .expect("寫入 monsters.toml");

        let mut world = World::new();
        let report = load_single_facet_from_dir(
            &mut world,
            Some(assets.as_ref()),
            dir.path(),
            MapFacet::Trammel,
        );

        assert_eq!(report.doors.spawned, 1, "僅應生成 1 扇屬於 Trammel 的門");
        assert_eq!(
            report.doors.rejected_kinds, 2,
            "應拒絕 Sign 與 PublicMoongate"
        );
        assert_eq!(report.doors.rejected_maps, 1, "應拒絕誤植於 Map 0 的門");
        assert_eq!(
            report.npcs_spawned, 1,
            "僅應生成 1 個合法且啟用的 Trammel NPC"
        );
        assert_eq!(report.disabled_spawners, 1, "應計入 1 個停用的刷怪點");
        assert_eq!(
            report.monsters_spawned, 0,
            "整份停用的 monsters.toml 不應生成"
        );
        assert_eq!(report.disabled_files, 1, "應計入 1 個停用檔案");
        assert_eq!(
            report.issues, 4,
            "合計應回報 2 類型拒絕 + 1 門跨大陸 + 1 NPC 跨大陸"
        );
    }

    #[test]
    fn non_felucca_towns_are_safe_zones_and_felucca_stays_guarded() {
        use crate::core::ecs::systems::region_notice::{RegionNoticeKind, format_region_notice};
        use crate::core::region::{RegionRuleQuery, SpellRuleKind};

        let assets = all_six_facets_memory_assets();
        let mut world = World::new();
        let report =
            load_world_facets_from_dir(&mut world, Some(assets.as_ref()), WORLD_FACETS_ROOT_DIR);
        assert_eq!(report.total_issues(), 0);

        let reg = &world
            .get_resource::<RegionRegistryResource>()
            .expect("應載入 RegionRegistryResource")
            .0;

        // 1. Map 1 (Trammel) 各大城鎮皆標記為 SafeZone
        let trammel_towns = [
            ("Britain", 1578, 1637),
            ("New Haven", 3478, 2551),
            ("Cove", 2225, 1135),
            ("Minoc", 2478, 486),
            ("Vesper", 2953, 623),
            ("Yew", 266, 768),
            ("Skara Brae", 613, 2202),
            ("Trinsic", 1893, 2650),
            ("Jhelom", 1397, 3782),
            ("Moonglow", 4545, 845),
            ("Magincia", 3657, 2067),
            ("Nujel'm", 3655, 1217),
            ("Serpent's Hold", 2970, 3421),
            ("Papua", 5735, 3206),
            ("Delucia", 5219, 4003),
            ("Heartwood", 7039, 383),
            ("Wind", 5330, 79),
        ];
        for (town, x, y) in trammel_towns {
            let def = reg
                .resolve_at(RegionMapFacet::Trammel, x, y)
                .unwrap_or_else(|| panic!("Trammel 城鎮 {town} ({x}, {y}) 應命中區域"));
            assert_eq!(
                def.kind(),
                RegionKind::SafeZone,
                "Trammel {town} 應為 SafeZone"
            );
            assert!(def.is_safe_zone(), "Trammel {town} 應為安全區");
            assert!(!def.allow_pvp(), "Trammel {town} 應禁止 PvP");
            assert!(
                !def.can_cast_spell(SpellRuleKind::Harmful),
                "Trammel {town} 應禁止有害法術"
            );
        }

        // 2. Map 2~5 各大城鎮皆標記為 SafeZone
        let other_facet_towns = [
            (RegionMapFacet::Ilshenar, "Ver Lor Reg", 840, 640),
            (RegionMapFacet::Malas, "Luna", 990, 520),
            (RegionMapFacet::Malas, "Umbra", 2066, 1271),
            (RegionMapFacet::Tokuno, "Zento", 736, 1256),
            (RegionMapFacet::Tokuno, "Tokuno Docks", 700, 1375),
            (RegionMapFacet::TerMur, "Royal City", 775, 3439),
        ];
        for (facet, town, x, y) in other_facet_towns {
            let def = reg
                .resolve_at(facet, x, y)
                .unwrap_or_else(|| panic!("{facet} 城鎮 {town} ({x}, {y}) 應命中區域"));
            assert_eq!(
                def.kind(),
                RegionKind::SafeZone,
                "{facet} {town} 應為 SafeZone"
            );
            assert!(def.is_safe_zone(), "{facet} {town} 應為安全區");
        }

        // 3. guards_disabled=true 城鎮、野外與地下城不被誤判為安全區
        let non_safe_points = [
            (RegionMapFacet::Trammel, "Buccaneer's Den", 2694, 2162),
            (RegionMapFacet::Trammel, "Wilderness", 1100, 1100),
            (RegionMapFacet::Trammel, "Khaldun Dungeon", 5500, 1400),
            (RegionMapFacet::Ilshenar, "Mistas (no guards)", 828, 1068),
            (
                RegionMapFacet::Ilshenar,
                "Lake Shire (no guards)",
                1204,
                1136,
            ),
            (RegionMapFacet::Malas, "Doom Guardian Room", 365, 15),
            (RegionMapFacet::Malas, "Wilderness", 1500, 1000),
            (RegionMapFacet::Tokuno, "Wilderness", 400, 400),
            (RegionMapFacet::TerMur, "NPC Encampment", 1091, 1130),
        ];
        for (facet, label, x, y) in non_safe_points {
            let rules = reg.rules_at(facet, x, y);
            assert!(
                !rules.is_safe_zone(),
                "{facet} {label} ({x}, {y}) 不應被誤標為安全區"
            );
        }

        // 4. Map 0 (Felucca) 同座標 Britain 不被設為安全區，維持 GuardZone
        let fel_britain = reg
            .resolve_at(RegionMapFacet::Felucca, 1578, 1637)
            .expect("Felucca Britain 應命中區域");
        assert_eq!(fel_britain.kind(), RegionKind::GuardZone);
        assert!(!fel_britain.is_safe_zone());
        assert!(fel_britain.is_guarded());

        // 5. 驗證進出城鎮提示狀態切換
        let outside = reg.resolve_at(RegionMapFacet::Malas, 1500, 1000);
        assert!(outside.is_none(), "Malas 城外應無城鎮區域");
        let luna = reg
            .resolve_at(RegionMapFacet::Malas, 990, 520)
            .expect("Malas Luna");
        assert_eq!(
            format_region_notice(luna, RegionNoticeKind::Enter),
            "You have entered Luna."
        );
        assert_eq!(
            format_region_notice(luna, RegionNoticeKind::Leave),
            "You have left Luna."
        );
    }

    #[test]
    fn facet_teleporters_load_without_root_teleporters_toml() {
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let unique_suffix = format!(
            "ardor_facet_tp_no_root_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let base_dir = std::env::temp_dir().join(unique_suffix);
        let _guard = TempDirGuard(base_dir.clone());

        let world_dir = base_dir.join("world");
        let felucca_dir = world_dir.join("felucca");
        std::fs::create_dir_all(&felucca_dir).expect("應可建立暫存 facet 目錄");

        // 確認根目錄 teleporters.toml 不存在
        let root_teleporters = base_dir.join("teleporters.toml");
        assert!(!root_teleporters.exists());

        let felucca_toml = r#"
[[bidirectional]]
forward_id = 1003
reverse_id = 1004
name = "Despise Dungeon Entrance"
kind = "dungeon_entrance"
cooldown_ms = 1000
a = { map = 0, min_x = 1298, max_x = 1301, min_y = 1078, max_y = 1081, min_z = -5, max_z = 10 }
dest_a_to_b = { map = 0, x = 5578, y = 635, z = 30 }
b = { map = 0, min_x = 5576, max_x = 5580, min_y = 636, max_y = 639, min_z = 25, max_z = 35 }
dest_b_to_a = { map = 0, x = 1299, y = 1084, z = 0 }

[[bidirectional]]
forward_id = 1005
reverse_id = 1006
name = "Shame Dungeon Entrance"
kind = "dungeon_entrance"
cooldown_ms = 1000
a = { map = 0, min_x = 511, max_x = 514, min_y = 1561, max_y = 1564 }
dest_a_to_b = { map = 0, x = 5395, y = 126, z = 0 }
b = { map = 0, min_x = 5394, max_x = 5397, min_y = 124, max_y = 127 }
dest_b_to_a = { map = 0, x = 512, y = 1566, z = 0 }
"#;
        std::fs::write(felucca_dir.join("teleporters.toml"), felucca_toml)
            .expect("應可寫入暫存 felucca/teleporters.toml");

        let mut ecs_world = World::new();
        ecs_world.insert_resource(crate::core::ecs::systems::teleport::MapRegistryResource(
            crate::core::map::MapRegistry::new(),
        ));
        ecs_world.insert_resource(
            crate::core::ecs::systems::teleporter_triggers::TeleporterReentryGuard::default(),
        );
        let summary = load_world_facets_from_dir(&mut ecs_world, None, &world_dir);
        assert_eq!(summary.total_issues(), 0);
        assert_eq!(summary.total_teleporters(), 4);

        let reg = ecs_world
            .get_resource::<crate::core::ecs::systems::teleporter_triggers::TeleporterTriggerRegistry>()
            .expect("應已建立 TeleporterTriggerRegistry");
        assert_eq!(reg.len(), 4);

        let player = ecs_world
            .spawn((
                crate::core::ecs::components::Player::default(),
                crate::core::ecs::components::Transform::new(
                    glam::Vec3::new(1299.0, 1080.0, 0.0),
                    0,
                    0,
                ),
            ))
            .id();

        let t0 = std::time::Instant::now();
        crate::core::ecs::systems::teleporter_triggers::process_teleporter_triggers_at(
            &mut ecs_world,
            t0,
        );
        let tr = ecs_world
            .get::<crate::core::ecs::components::Transform>(player)
            .expect("玩家應保有 Transform");
        assert_eq!(
            (
                tr.map_id,
                tr.position.x.round() as i32,
                tr.position.y.round() as i32,
                tr.position.z.round() as i32
            ),
            (0, 5578, 635, 30)
        );

        ecs_world
            .get_mut::<crate::core::ecs::components::Transform>(player)
            .expect("玩家應保有 Transform")
            .position = glam::Vec3::new(512.0, 1562.0, 0.0);
        crate::core::ecs::systems::teleporter_triggers::process_teleporter_triggers_at(
            &mut ecs_world,
            t0 + std::time::Duration::from_secs(2),
        );
        let tr = ecs_world
            .get::<crate::core::ecs::components::Transform>(player)
            .expect("玩家應保有 Transform");
        assert_eq!(
            (
                tr.map_id,
                tr.position.x.round() as i32,
                tr.position.y.round() as i32,
                tr.position.z.round() as i32
            ),
            (0, 5395, 126, 0)
        );
    }
}
