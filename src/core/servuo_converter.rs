//! ServUO 社群世界裝飾、刷怪與系統參考資料全量解析／分類／轉換器。
//!
//! 支援讀取多個來源路徑（例如 `/Users/lai/Project/ServUO/Data` 與 `/Users/lai/Project/ServUO/Spawns`），
//! 依 `ardor-uo` 分層規範自動轉換與校驗：
//! - **公共月門樣板**：`data/world/public_moongates.cfg`（僅保留 `PublicMoongate`）
//! - **各大陸分類配置**（`data/world/<facet>/`）：
//!   - `doors.cfg`（建築物門）
//!   - `signs.cfg`（商店招牌，含 `Data/signs.cfg` 與裝飾檔招牌）
//!   - `statics.cfg`（靜態世界裝飾，與月門樣板隔離）
//!   - `npcs.toml` / `monsters.toml` / `animals.toml`（來自 `Spawns/*.xml` 與裝飾檔，結合 `mobiles.cfg` 與 `SpawnDefinitions.xml` 自動分類）
//!   - `teleporters.toml`（來自 `Data/teleporters.csv`）
//!   - `regions.toml`（來自 `Data/Regions.xml`）
//!   - `locations.toml`（來自 `Data/Locations/*.xml`）
//!   - `harvest_locs.toml`（來自 `Data/HarvestLocs/*.cfg`）
//! - **全域系統參考資料**（`data/reference/`）：
//!   - `treasure_coords.toml`、`body_table.toml`、`containers.toml`、`spawn_groups.toml`、
//!     `mobile_catalog.toml`、`item_catalog.toml`、`house_components.toml`、`bulk_orders.toml`、
//!     `names.toml`、`guide_shops.toml`
//!
//! 絕不修改來源目錄內任何檔案；非測試程式碼零 `.unwrap()`/`.expect()`/`panic!()`。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::core::ecs::systems::spawner::{
    SpawnDefinition, SpawnEntry, SpawnerDensityConfig, clamp_spawner_max_count,
    is_wandering_healer_spawner, parse_spawn_config_for_facet,
};
use crate::core::map::{MapFacet, MapRegistry};
use crate::core::servuo_extra_parsers::{
    ParsedLocation, ParsedRegion, ParsedTeleporterRow, classify_harvest_filename,
    convert_reference_body_table_cfg, convert_reference_bulk_orders,
    convert_reference_containers_cfg, convert_reference_guide_definitions,
    convert_reference_house_components, convert_reference_names_xml,
    convert_reference_spawn_groups, convert_reference_treasure_cfg, convert_reference_tree_catalog,
    parse_servuo_harvest_cfg, parse_servuo_locations_xml, parse_servuo_mobiles_catalog,
    parse_servuo_regions_xml, parse_servuo_signs_cfg, parse_servuo_spawn_groups_xml,
    parse_servuo_teleporters_csv, parse_single_facet, render_facet_harvest_toml,
    render_facet_locations_toml, render_facet_regions_toml, render_facet_statics_cfg,
    render_facet_teleporters_toml,
};
use crate::core::world_deco_loader::{
    DecoEntry, DecoKind, SIGN_ITEM_ID, parse_cfg_str, parse_deco_line,
};
use crate::core::world_door_generator::DEFAULT_WORLD_DOOR_BASE_ID;
use crate::core::world_facet_loader::{
    FACET_ANIMALS_FILE, FACET_DOORS_FILE, FACET_MONSTERS_FILE, FACET_NPCS_FILE, FACET_SIGNS_FILE,
    WORLD_REFERENCE_ROOT_DIR, WorldFacetCategory, facet_category_path,
};

/// 建議放置 ServUO 社群原始檔案之預設來源目錄
pub const DEFAULT_SERVUO_SOURCE_DIR: &str = "data/servuo";

/// 轉換工具錯誤類型
#[derive(Debug, Error)]
pub enum ServUoConvertError {
    /// 檔案系統 I/O 錯誤
    #[error("檔案讀寫失敗 ({path}): {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// 來源路徑不存在
    #[error("ServUO 來源路徑不存在: {0}")]
    SourceNotFound(PathBuf),
}

/// 轉換輸出設定
#[derive(Debug, Clone)]
pub struct ServUoConvertOptions {
    /// 公共月門樣板輸出路徑（預設 `data/world/public_moongates.cfg`）
    pub moongates_cfg_path: PathBuf,
    /// 各大陸配置根目錄（預設 `data/world`）
    pub world_facets_root: PathBuf,
    /// 全域參考資料輸出根目錄（預設 `data/reference`）
    pub reference_root: PathBuf,
    /// 當來源檔路徑與內容皆未指定大陸時的預設目標大陸（`None` 時記入需人工確認）
    pub default_facet: Option<MapFacet>,
    /// 是否為演練模式（`true` 時僅解析、校驗與統計，不寫入磁碟）
    pub dry_run: bool,
    /// 是否保留目標檔既有條目並去重合併（預設 `true`）
    pub merge_existing: bool,
}

impl Default for ServUoConvertOptions {
    fn default() -> Self {
        Self {
            moongates_cfg_path: PathBuf::from("data/world/public_moongates.cfg"),
            world_facets_root: PathBuf::from("data/world"),
            reference_root: PathBuf::from(WORLD_REFERENCE_ROOT_DIR),
            default_facet: None,
            dry_run: true,
            merge_existing: true,
        }
    }
}

/// 單一大陸轉換統計
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FacetConvertStats {
    pub doors: usize,
    pub signs: usize,
    pub statics: usize,
    pub npcs: usize,
    pub monsters: usize,
    pub animals: usize,
    pub teleporters: usize,
    pub regions: usize,
    pub locations: usize,
    pub harvest_mining: usize,
    pub harvest_lumber: usize,
}

/// 需人工確認或略過項目紀錄
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertNotice {
    /// 來源檔案路徑
    pub source_file: String,
    /// 行號（若適用）
    pub line: usize,
    /// 原因說明（繁體中文）
    pub reason: String,
}

/// ServUO 轉換彙總報告
#[derive(Debug, Default, Clone)]
pub struct ServUoConvertReport {
    /// 已掃描檔案數
    pub scanned_files: usize,
    /// 公共月門轉入筆數（依 map_id 統計）
    pub moongates_by_facet: BTreeMap<u8, usize>,
    /// 各大陸分類轉入統計（鍵為 map_id 0..=5）
    pub facets: BTreeMap<u8, FacetConvertStats>,
    /// 全域參考資料轉入統計（檔名 -> 筆數）
    pub reference_tables: BTreeMap<String, usize>,
    /// 因重複已略過筆數
    pub duplicates_skipped: usize,
    /// 非目標項目／過時檔案安全略過筆數
    pub non_target_skipped: usize,
    /// 以類別預設外觀（fallback body_id）轉入之生物條目數
    pub fallback_creature_entries: usize,
    /// 實際寫入或更新的檔案清單
    pub written_files: Vec<PathBuf>,
    /// 需人工確認或校驗失敗項目清單
    pub notices: Vec<ConvertNotice>,
}

impl ServUoConvertReport {
    /// 公共月門轉入總筆數
    #[must_use]
    pub fn total_moongates(&self) -> usize {
        self.moongates_by_facet.values().copied().sum()
    }

    /// 產生繁體中文格式化統計摘要
    #[must_use]
    pub fn format_summary(&self, dry_run: bool) -> String {
        let mut out = String::new();
        out.push_str(if dry_run {
            "=== ServUO 世界資料轉換摘要（演練模式 Dry-Run，未寫入檔案）===\n"
        } else {
            "=== ServUO 世界資料轉換摘要（已寫入目標檔案）===\n"
        });
        out.push_str(&format!(
            "已掃描檔案：{} | 公共月門：{} | 重複略過：{} | 略過非目標/舊檔：{} | 預設外觀生物：{} | 異常/審核提示：{}\n",
            self.scanned_files,
            self.total_moongates(),
            self.duplicates_skipped,
            self.non_target_skipped,
            self.fallback_creature_entries,
            self.notices.len()
        ));
        out.push_str("\n各大陸分流統計：\n");
        for facet in MapFacet::ALL {
            let map_id = facet.as_u8();
            let gates = self.moongates_by_facet.get(&map_id).copied().unwrap_or(0);
            let s = self.facets.get(&map_id).cloned().unwrap_or_default();
            out.push_str(&format!(
                "  - {:<9} (Map {}): 月門={:>3}, 門={:>4}, 招牌={:>4}, 靜態={:>6}, NPC={:>4}, 怪物={:>5}, 動物={:>4}, 傳送={:>4}, 區域={:>3}, 地標={:>3}, 採礦={:>4}, 伐木={:>4}\n",
                facet.name(),
                map_id,
                gates,
                s.doors,
                s.signs,
                s.statics,
                s.npcs,
                s.monsters,
                s.animals,
                s.teleporters,
                s.regions,
                s.locations,
                s.harvest_mining,
                s.harvest_lumber
            ));
        }
        if !self.reference_tables.is_empty() {
            out.push_str("\n全域參考資料表（data/reference/）：\n");
            for (name, count) in &self.reference_tables {
                out.push_str(&format!("  - {name}: {count} 筆\n"));
            }
        }
        if !self.written_files.is_empty() {
            out.push_str(&format!(
                "\n實際寫入／更新檔案（共 {} 檔）：\n",
                self.written_files.len()
            ));
            for path in &self.written_files {
                out.push_str(&format!("  - {}\n", path.display()));
            }
        }
        if !self.notices.is_empty() {
            out.push_str(&format!(
                "\n異常／需人工確認項目（共 {} 筆，最多顯示前 20 筆）：\n",
                self.notices.len()
            ));
            for notice in self.notices.iter().take(20) {
                if notice.line > 0 {
                    out.push_str(&format!(
                        "  - [{}:{}] {}\n",
                        notice.source_file, notice.line, notice.reason
                    ));
                } else {
                    out.push_str(&format!("  - [{}] {}\n", notice.source_file, notice.reason));
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConvertedMoongate {
    map_id: u8,
    x: i32,
    y: i32,
    z: i8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConvertedDecoItem {
    item_id: u16,
    x: i32,
    y: i32,
    z: i8,
    label: Option<String>,
}

#[derive(Debug, Clone)]
struct ConvertedSpawner {
    spawn_id: String,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    max_count: usize,
    home_range: u16,
    min_delay_s: u64,
    max_delay_s: u64,
    entries: Vec<SpawnEntry>,
}

#[derive(Debug, Default)]
struct FacetBucket {
    doors: Vec<ConvertedDecoItem>,
    signs: Vec<ConvertedDecoItem>,
    statics: Vec<(u16, i32, i32, i8)>,
    npcs: Vec<ConvertedSpawner>,
    monsters: Vec<ConvertedSpawner>,
    animals: Vec<ConvertedSpawner>,
    teleporters: Vec<ParsedTeleporterRow>,
    regions: Vec<ParsedRegion>,
    locations: Vec<ParsedLocation>,
    mining_locs: Vec<(u16, u16)>,
    lumber_locs: Vec<(u16, u16)>,
}

#[derive(Debug, Default)]
struct ConversionBuckets {
    moongates: BTreeMap<u8, Vec<ConvertedMoongate>>,
    facets: BTreeMap<u8, FacetBucket>,
    reference_outputs: BTreeMap<String, (String, usize)>,
}

/// 結合 `Data/mobiles.cfg` 與 `Data/SpawnDefinitions.xml` 的動態生物分類上下文
#[derive(Debug, Default)]
struct CreatureClassifier {
    mobile_animals: HashSet<String>,
    mobile_npcs: HashSet<String>,
    mobile_monsters: HashSet<String>,
    spawn_groups: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreatureClass {
    Npc,
    Monster,
    Animal,
}

#[derive(Debug, Clone)]
struct CreatureResolution {
    class: CreatureClass,
    body_id: u16,
    display_name: String,
    used_fallback: bool,
}

#[derive(Debug, Clone)]
struct ServUoBlockHeader {
    type_name: String,
    item_id: Option<u16>,
    props: BTreeMap<String, String>,
}

/// 單一來源入口（向後相容）
pub fn convert_servuo_source(
    source_path: impl AsRef<Path>,
    options: &ServUoConvertOptions,
) -> Result<ServUoConvertReport, ServUoConvertError> {
    convert_servuo_sources(&[source_path.as_ref().to_path_buf()], options)
}

/// 掃描多個 ServUO 來源目錄／檔案（如 `ServUO/Data` 與 `ServUO/Spawns`），全量解析、校驗並轉換輸出。
pub fn convert_servuo_sources(
    sources: &[PathBuf],
    options: &ServUoConvertOptions,
) -> Result<ServUoConvertReport, ServUoConvertError> {
    let mut all_files = Vec::new();
    for src in sources {
        if !src.exists() {
            return Err(ServUoConvertError::SourceNotFound(src.clone()));
        }
        collect_all_files(src, &mut all_files)?;
    }
    all_files.sort();
    all_files.dedup();

    let registry = MapRegistry::new();
    let mut classifier = CreatureClassifier::default();
    let mut buckets = ConversionBuckets::default();
    let mut report = ServUoConvertReport::default();

    // 階段 1：預載 `mobiles.cfg` 與 `SpawnDefinitions.xml`，建立生物分類知識庫與群組展開表
    let mut bulk_order_files: Vec<(String, String, String)> = Vec::new();
    let mut house_component_files: Vec<(String, String)> = Vec::new();

    for file_path in &all_files {
        let lower_name = file_name_lower(file_path);
        if lower_name == "mobiles.cfg" {
            if let Ok(content) = fs::read_to_string(file_path) {
                let (animals, npcs, monsters, categories) = parse_servuo_mobiles_catalog(&content);
                classifier.mobile_animals = animals;
                classifier.mobile_npcs = npcs;
                classifier.mobile_monsters = monsters;
                let (toml, count) = convert_reference_tree_catalog(
                    "ServUO 生物分類目錄（轉換自 Data/mobiles.cfg）",
                    &categories,
                );
                buckets
                    .reference_outputs
                    .insert("mobile_catalog.toml".to_string(), (toml, count));
            }
        } else if lower_name == "spawndefinitions.xml"
            && let Ok(content) = fs::read_to_string(file_path)
        {
            classifier.spawn_groups = parse_servuo_spawn_groups_xml(&content);
            let (toml, count) = convert_reference_spawn_groups(&classifier.spawn_groups);
            buckets
                .reference_outputs
                .insert("spawn_groups.toml".to_string(), (toml, count));
        }
    }

    // 階段 2：依檔案角色分派解析全部來源檔
    for file_path in &all_files {
        report.scanned_files += 1;
        let display_path = file_path.display().to_string();
        let lower_path = display_path.to_ascii_lowercase();
        let lower_name = file_name_lower(file_path);

        // 略過系統隱藏檔、二進位檔與舊版備份目錄
        if lower_name == ".ds_store"
            || lower_name.ends_with(".bin")
            || lower_name.ends_with(".graph")
            || lower_name == "teleportersold.csv"
            || lower_name == "preloadedtc.xml"
            || lower_name == "objects.xml"
            || lower_name == "models.txt"
            || lower_name == "common.map"
            || lower_name == "shrink.cfg"
            || lower_name == "pageresponse.cfg"
            || lower_name == "settings.xml"
            || lower_path.contains("/decoration/old/")
        {
            report.non_target_skipped += 1;
            continue;
        }

        // 已於階段 1 處理
        if lower_name == "mobiles.cfg" || lower_name == "spawndefinitions.xml" {
            continue;
        }

        let content = fs::read_to_string(file_path).map_err(|source| ServUoConvertError::Io {
            path: file_path.clone(),
            source,
        })?;

        // 2.1 全域參考表與特殊目錄
        if lower_name == "signs.cfg" && !lower_path.contains("/decoration/") {
            let (signs, issues) = parse_servuo_signs_cfg(&content, &registry);
            for (line_no, reason) in issues {
                report.notices.push(ConvertNotice {
                    source_file: display_path.clone(),
                    line: line_no,
                    reason,
                });
            }
            for s in signs {
                for facet in s.facets {
                    buckets.facets.entry(facet.as_u8()).or_default().signs.push(
                        ConvertedDecoItem {
                            item_id: s.item_id,
                            x: s.x,
                            y: s.y,
                            z: s.z,
                            label: Some(s.label.clone()),
                        },
                    );
                }
            }
            continue;
        }

        if lower_name == "teleporters.csv" {
            let (rows, issues) = parse_servuo_teleporters_csv(&content, &registry);
            for (line_no, reason) in issues {
                report.notices.push(ConvertNotice {
                    source_file: display_path.clone(),
                    line: line_no,
                    reason,
                });
            }
            for row in rows {
                buckets
                    .facets
                    .entry(row.src_facet.as_u8())
                    .or_default()
                    .teleporters
                    .push(row);
            }
            continue;
        }

        if lower_name == "regions.xml" {
            let by_map = parse_servuo_regions_xml(&content);
            for (map_id, regions) in by_map {
                buckets
                    .facets
                    .entry(map_id)
                    .or_default()
                    .regions
                    .extend(regions);
            }
            continue;
        }

        if lower_path.contains("/locations/") && lower_name.ends_with(".xml") {
            let stem = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if let Some(facet) = parse_single_facet(stem) {
                let (locs, skipped) = parse_servuo_locations_xml(&content, facet, &registry);
                report.non_target_skipped += skipped;
                buckets
                    .facets
                    .entry(facet.as_u8())
                    .or_default()
                    .locations
                    .extend(locs);
            }
            continue;
        }

        if lower_path.contains("/harvestlocs/") && lower_name.ends_with(".cfg") {
            if let Some((facet, is_mining)) = classify_harvest_filename(file_path) {
                let (coords, skipped) = parse_servuo_harvest_cfg(&content, facet, &registry);
                report.non_target_skipped += skipped;
                let bucket = buckets.facets.entry(facet.as_u8()).or_default();
                if is_mining {
                    bucket.mining_locs.extend(coords);
                } else {
                    bucket.lumber_locs.extend(coords);
                }
            }
            continue;
        }

        if lower_name == "treasure.cfg" {
            let (toml, count) = convert_reference_treasure_cfg(&content, &registry);
            buckets
                .reference_outputs
                .insert("treasure_coords.toml".to_string(), (toml, count));
            continue;
        }
        if lower_name == "bodytable.cfg" {
            let (toml, count) = convert_reference_body_table_cfg(&content);
            buckets
                .reference_outputs
                .insert("body_table.toml".to_string(), (toml, count));
            continue;
        }
        if lower_name == "containers.cfg" {
            let (toml, count) = convert_reference_containers_cfg(&content);
            buckets
                .reference_outputs
                .insert("containers.toml".to_string(), (toml, count));
            continue;
        }
        if lower_name == "names.xml" {
            let (toml, count) = convert_reference_names_xml(&content);
            buckets
                .reference_outputs
                .insert("names.toml".to_string(), (toml, count));
            continue;
        }
        if lower_name == "items.cfg" {
            let (_, _, _, categories) = parse_servuo_mobiles_catalog(&content);
            let (toml, count) = convert_reference_tree_catalog(
                "ServUO 物品分類目錄（轉換自 Data/items.cfg）",
                &categories,
            );
            buckets
                .reference_outputs
                .insert("item_catalog.toml".to_string(), (toml, count));
            continue;
        }
        if lower_path.contains("/guide/") && lower_name == "definitions.cfg" {
            let (toml, count) = convert_reference_guide_definitions(&content);
            buckets
                .reference_outputs
                .insert("guide_shops.toml".to_string(), (toml, count));
            continue;
        }
        if lower_path.contains("/bulk orders/") && lower_name.ends_with(".cfg") {
            let profession = file_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("Unknown")
                .to_string();
            let group_name = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("group")
                .to_string();
            bulk_order_files.push((profession, group_name, content));
            continue;
        }
        if lower_path.contains("/components/") && lower_name.ends_with(".txt") {
            let kind = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("misc")
                .to_string();
            house_component_files.push((kind, content));
            continue;
        }

        // 2.2 裝飾檔（`.cfg`）與刷怪檔（`.xml`）
        let inferred_facets = infer_facets_from_path(file_path, options.default_facet);
        if lower_name.ends_with(".cfg") {
            parse_servuo_cfg_content(
                &display_path,
                &content,
                &inferred_facets,
                &registry,
                &classifier,
                &mut buckets,
                &mut report,
            );
        } else if lower_name.ends_with(".xml") {
            parse_servuo_xml_spawners(
                &display_path,
                &content,
                &inferred_facets,
                &registry,
                &classifier,
                &mut buckets,
                &mut report,
            );
        }
    }

    if !bulk_order_files.is_empty() {
        let (toml, count) = convert_reference_bulk_orders(&bulk_order_files);
        buckets
            .reference_outputs
            .insert("bulk_orders.toml".to_string(), (toml, count));
    }
    if !house_component_files.is_empty() {
        let (toml, count) = convert_reference_house_components(&house_component_files);
        buckets
            .reference_outputs
            .insert("house_components.toml".to_string(), (toml, count));
    }

    // 階段 3：依位面與 (x, y) 座標推導城鎮／地下城／區域名稱，套用可讀 spawn_id 與 12 碼去重
    apply_readable_spawner_ids_to_buckets(&mut buckets, options);

    // 階段 4：套用刷怪點單點數量收斂與野外流浪治療師空間稀疏過濾
    let density_config = SpawnerDensityConfig::default();
    apply_density_limits_to_buckets(&mut buckets, &density_config);

    apply_buckets_to_targets(&buckets, options, &mut report)?;
    Ok(report)
}

fn collect_all_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ServUoConvertError> {
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|source| ServUoConvertError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ServUoConvertError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_all_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn file_name_lower(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// 依路徑目錄名與檔名推斷所屬大陸（支援 `Britannia`、`Ter Mur`、`Exodus`、`Wrong` 等）
#[must_use]
pub fn infer_facets_from_path(path: &Path, default_facet: Option<MapFacet>) -> Vec<MapFacet> {
    let mut detected = Vec::new();
    for component in path.components() {
        let Some(text) = component.as_os_str().to_str() else {
            continue;
        };
        let lower = text.to_ascii_lowercase();
        let stem = lower.trim_end_matches(".cfg").trim_end_matches(".xml");
        if stem == "britannia"
            || stem.contains("britannia")
            || stem == "wrong"
            || stem == "wrongmaze"
        {
            push_unique_facet(&mut detected, MapFacet::Felucca);
            push_unique_facet(&mut detected, MapFacet::Trammel);
        }
        if stem == "felucca" || stem.contains("felucca") {
            push_unique_facet(&mut detected, MapFacet::Felucca);
        }
        if stem == "trammel" || stem.contains("trammel") {
            push_unique_facet(&mut detected, MapFacet::Trammel);
        }
        if stem == "ilshenar"
            || stem.contains("ilshenar")
            || stem == "exodus"
            || stem.contains("exodus")
        {
            push_unique_facet(&mut detected, MapFacet::Ilshenar);
        }
        if stem == "malas" || stem.contains("malas") {
            push_unique_facet(&mut detected, MapFacet::Malas);
        }
        if stem == "tokuno" || stem.contains("tokuno") {
            push_unique_facet(&mut detected, MapFacet::Tokuno);
        }
        if stem == "termur"
            || stem == "ter_mur"
            || stem == "ter mur"
            || stem.contains("termur")
            || stem.contains("ter_mur")
            || stem.contains("ter mur")
        {
            push_unique_facet(&mut detected, MapFacet::TerMur);
        }
    }

    if detected.is_empty()
        && let Some(fallback) = default_facet
    {
        detected.push(fallback);
    }
    detected
}

fn push_unique_facet(list: &mut Vec<MapFacet>, facet: MapFacet) {
    if !list.contains(&facet) {
        list.push(facet);
    }
}

fn parse_servuo_cfg_content(
    source_file: &str,
    content: &str,
    inferred_facets: &[MapFacet],
    registry: &MapRegistry,
    classifier: &CreatureClassifier,
    buckets: &mut ConversionBuckets,
    report: &mut ServUoConvertReport,
) {
    let mut active_facets: Vec<MapFacet> = inferred_facets.to_vec();
    let mut current_header: Option<ServUoBlockHeader> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_cfg_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = strip_keyword_ci(line, "map") {
            let token = rest.trim_start_matches('=').trim();
            let parsed = parse_facet_token(token);
            if parsed.is_empty() {
                report.notices.push(ConvertNotice {
                    source_file: source_file.to_string(),
                    line: line_no,
                    reason: format!("無法識別 Map 指令目標 '{token}'，已略過"),
                });
            } else {
                active_facets = parsed;
            }
            continue;
        }

        if line.contains('(') && looks_like_inline_deco_line(line) {
            let default_map = active_facets.first().map_or(0, |f| f.as_u8());
            if let Ok(Some(action)) = parse_deco_line(line, default_map) {
                match action {
                    crate::core::world_deco_loader::LineAction::Entry(entry) => {
                        let targets = if line.to_ascii_lowercase().contains("map=") {
                            match MapFacet::from_index(entry.map_id) {
                                Ok(f) => vec![f],
                                Err(_) => continue,
                            }
                        } else if active_facets.is_empty() {
                            report.notices.push(ConvertNotice {
                                source_file: source_file.to_string(),
                                line: line_no,
                                reason: "無法從路徑或 Map 指令判斷所屬大陸".to_string(),
                            });
                            continue;
                        } else {
                            active_facets.clone()
                        };
                        for facet in targets {
                            route_inline_deco_entry(
                                source_file,
                                line_no,
                                facet,
                                &entry,
                                registry,
                                buckets,
                                report,
                            );
                        }
                        continue;
                    }
                    crate::core::world_deco_loader::LineAction::SetMap(m) => {
                        if let Ok(f) = MapFacet::from_index(m) {
                            active_facets = vec![f];
                        }
                        continue;
                    }
                }
            }
        }

        if let Some((x, y, z, line_props)) = parse_servuo_coord_line(line) {
            let Some(header) = current_header.as_ref() else {
                report.notices.push(ConvertNotice {
                    source_file: source_file.to_string(),
                    line: line_no,
                    reason: format!("座標行 ({x}, {y}, {z}) 缺少前導類型標頭，已略過"),
                });
                continue;
            };

            let mut merged_props = header.props.clone();
            merged_props.extend(line_props);

            let targets = if let Some(map_val) = merged_props.get("map") {
                let parsed = parse_facet_token(map_val);
                if parsed.is_empty() {
                    continue;
                }
                parsed
            } else if active_facets.is_empty() {
                report.notices.push(ConvertNotice {
                    source_file: source_file.to_string(),
                    line: line_no,
                    reason: format!("物件 {} ({x}, {y}, {z}) 無法判斷所屬大陸", header.type_name),
                });
                continue;
            } else {
                active_facets.clone()
            };

            for facet in targets {
                route_servuo_block_entry(
                    source_file,
                    line_no,
                    facet,
                    header,
                    &merged_props,
                    x,
                    y,
                    z,
                    registry,
                    classifier,
                    buckets,
                    report,
                );
            }
            continue;
        }

        if let Some(header) = parse_servuo_block_header(line) {
            current_header = Some(header);
        } else {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: line_no,
                reason: format!("無法解析的 ServUO 設定行：{line}"),
            });
        }
    }
}

fn route_inline_deco_entry(
    source_file: &str,
    line_no: usize,
    facet: MapFacet,
    entry: &DecoEntry,
    registry: &MapRegistry,
    buckets: &mut ConversionBuckets,
    report: &mut ServUoConvertReport,
) {
    let Some(z) = validate_coord_and_z(
        source_file,
        line_no,
        facet,
        entry.x,
        entry.y,
        entry.z,
        registry,
        report,
    ) else {
        return;
    };

    let map_id = facet.as_u8();
    match entry.kind {
        DecoKind::PublicMoongate => {
            buckets
                .moongates
                .entry(map_id)
                .or_default()
                .push(ConvertedMoongate {
                    map_id,
                    x: entry.x,
                    y: entry.y,
                    z,
                });
        }
        DecoKind::Door => {
            buckets
                .facets
                .entry(map_id)
                .or_default()
                .doors
                .push(ConvertedDecoItem {
                    item_id: entry.item_id,
                    x: entry.x,
                    y: entry.y,
                    z,
                    label: None,
                });
        }
        DecoKind::Sign => {
            buckets
                .facets
                .entry(map_id)
                .or_default()
                .signs
                .push(ConvertedDecoItem {
                    item_id: entry.item_id,
                    x: entry.x,
                    y: entry.y,
                    z,
                    label: entry.label.clone(),
                });
        }
        DecoKind::Banker => {
            let Some((ux, uy)) = to_u16_coords(entry.x, entry.y) else {
                return;
            };
            buckets
                .facets
                .entry(map_id)
                .or_default()
                .npcs
                .push(ConvertedSpawner {
                    spawn_id: format!("servuo_{}_banker_{}_{}", facet.dir_name(), entry.x, entry.y),
                    map_id,
                    x: ux,
                    y: uy,
                    z,
                    max_count: 1,
                    home_range: 2,
                    min_delay_s: 300,
                    max_delay_s: 300,
                    entries: vec![SpawnEntry::creature(400, "銀行員")],
                });
        }
        DecoKind::Static => {
            buckets.facets.entry(map_id).or_default().statics.push((
                entry.item_id,
                entry.x,
                entry.y,
                z,
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn route_servuo_block_entry(
    source_file: &str,
    line_no: usize,
    facet: MapFacet,
    header: &ServUoBlockHeader,
    props: &BTreeMap<String, String>,
    x: i32,
    y: i32,
    z_raw: i32,
    registry: &MapRegistry,
    classifier: &CreatureClassifier,
    buckets: &mut ConversionBuckets,
    report: &mut ServUoConvertReport,
) {
    let Some(z) = validate_coord_and_z(source_file, line_no, facet, x, y, z_raw, registry, report)
    else {
        return;
    };

    let map_id = facet.as_u8();
    let ty_lower = header.type_name.to_ascii_lowercase();

    // 1) 公共月門
    if ty_lower == "publicmoongate" || ty_lower.ends_with("publicmoongate") {
        buckets
            .moongates
            .entry(map_id)
            .or_default()
            .push(ConvertedMoongate { map_id, x, y, z });
        return;
    }

    // 2) 建築物門
    if is_servuo_door_type(&ty_lower) {
        let item_id = header
            .item_id
            .or_else(|| props.get("itemid").and_then(|v| parse_u16_token(v)))
            .unwrap_or(DEFAULT_WORLD_DOOR_BASE_ID);
        buckets
            .facets
            .entry(map_id)
            .or_default()
            .doors
            .push(ConvertedDecoItem {
                item_id,
                x,
                y,
                z,
                label: None,
            });
        return;
    }

    // 3) 商店招牌
    if is_servuo_sign_type(&ty_lower) {
        let item_id = header
            .item_id
            .or_else(|| props.get("itemid").and_then(|v| parse_u16_token(v)))
            .unwrap_or(SIGN_ITEM_ID);
        let label = props
            .get("name")
            .or_else(|| props.get("label"))
            .or_else(|| props.get("text"))
            .cloned()
            .filter(|s| !s.trim().is_empty());
        buckets
            .facets
            .entry(map_id)
            .or_default()
            .signs
            .push(ConvertedDecoItem {
                item_id,
                x,
                y,
                z,
                label,
            });
        return;
    }

    // 4) 靜態裝飾物件（具 ItemID 或 Static 類型）→ 獨立寫入各大陸 statics.cfg，不汙染月門樣板
    let resolved_item_id = header
        .item_id
        .or_else(|| props.get("itemid").and_then(|v| parse_u16_token(v)));
    if ty_lower == "static" || ty_lower.contains("static") || resolved_item_id.is_some() {
        if let Some(item_id) = resolved_item_id {
            buckets
                .facets
                .entry(map_id)
                .or_default()
                .statics
                .push((item_id, x, y, z));
        } else {
            report.non_target_skipped += 1;
        }
        return;
    }

    // 5) 生物（NPC / 怪物 / 動物）
    if let Some(res) = resolve_creature(classifier, &header.type_name) {
        let Some((ux, uy)) = to_u16_coords(x, y) else {
            return;
        };
        if res.used_fallback {
            report.fallback_creature_entries += 1;
        }
        let spawner = ConvertedSpawner {
            spawn_id: format!(
                "servuo_{}_{}_{}_{}",
                facet.dir_name(),
                sanitize_id(&ty_lower),
                x,
                y
            ),
            map_id,
            x: ux,
            y: uy,
            z,
            max_count: 1,
            home_range: if res.class == CreatureClass::Npc {
                2
            } else {
                8
            },
            min_delay_s: if res.class == CreatureClass::Npc {
                300
            } else {
                60
            },
            max_delay_s: if res.class == CreatureClass::Npc {
                300
            } else {
                120
            },
            entries: vec![SpawnEntry::creature(res.body_id, res.display_name)],
        };
        let bucket = buckets.facets.entry(map_id).or_default();
        match res.class {
            CreatureClass::Npc => bucket.npcs.push(spawner),
            CreatureClass::Monster => bucket.monsters.push(spawner),
            CreatureClass::Animal => bucket.animals.push(spawner),
        }
        return;
    }

    // 6) 其餘無 ItemID 之腳本物件（如 Addon / Teleporter 腳本 / 任務物件）安全略過
    report.non_target_skipped += 1;
}

/// 解析 ServUO XmlSpawner（`*.xml`）
fn parse_servuo_xml_spawners(
    source_file: &str,
    content: &str,
    inferred_facets: &[MapFacet],
    registry: &MapRegistry,
    classifier: &CreatureClassifier,
    buckets: &mut ConversionBuckets,
    report: &mut ServUoConvertReport,
) {
    let mut cursor = 0usize;
    let mut point_idx = 0usize;

    while let Some(start_rel) = content[cursor..].find("<Points>") {
        let block_start = cursor + start_rel + "<Points>".len();
        let Some(end_rel) = content[block_start..].find("</Points>") else {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: 0,
                reason: "XML <Points> 標籤未閉合，已中止後續解析".to_string(),
            });
            break;
        };
        let block = &content[block_start..block_start + end_rel];
        cursor = block_start + end_rel + "</Points>".len();
        point_idx += 1;

        let map_str = extract_xml_tag(block, "Map");
        let target_facets = match map_str.as_deref() {
            Some(token) if !token.trim().is_empty() => parse_facet_token(token.trim()),
            _ => inferred_facets.to_vec(),
        };
        if target_facets.is_empty() {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: point_idx,
                reason: "XML 刷怪點缺少有效 <Map>，已略過".to_string(),
            });
            continue;
        }

        let Some(x) = extract_xml_tag(block, "CentreX").and_then(|v| v.trim().parse::<i32>().ok())
        else {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: point_idx,
                reason: "XML 刷怪點缺少有效 <CentreX>，已略過".to_string(),
            });
            continue;
        };
        let Some(y) = extract_xml_tag(block, "CentreY").and_then(|v| v.trim().parse::<i32>().ok())
        else {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: point_idx,
                reason: "XML 刷怪點缺少有效 <CentreY>，已略過".to_string(),
            });
            continue;
        };
        let z_raw = extract_xml_tag(block, "CentreZ")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        let max_count = extract_xml_tag(block, "MaxCount")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&c| c > 0)
            .unwrap_or(1);
        let home_range = extract_xml_tag(block, "Range")
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(8);

        let delay_in_sec = extract_xml_tag(block, "DelayInSec")
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(true);
        let delay_mult = if delay_in_sec { 1u64 } else { 60u64 };

        let min_delay_s = extract_xml_tag(block, "MinDelay")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|v| v.saturating_mul(delay_mult).max(1))
            .unwrap_or(60);
        let max_delay_s = extract_xml_tag(block, "MaxDelay")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|v| v.saturating_mul(delay_mult).max(min_delay_s))
            .unwrap_or_else(|| min_delay_s.max(120));

        let raw_id = extract_xml_tag(block, "UniqueId")
            .or_else(|| extract_xml_tag(block, "Name"))
            .map(|s| sanitize_id(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("xml_point_{point_idx}"));

        let objects_raw = extract_xml_tag(block, "Objects2")
            .or_else(|| extract_xml_tag(block, "Objects"))
            .unwrap_or_default();
        let raw_names = parse_xml_spawner_objects(&objects_raw);
        if raw_names.is_empty() {
            report.non_target_skipped += 1;
            continue;
        }

        // 若引用 SpawnDefinitions.xml 群組名稱則展開
        let mut expanded_names = Vec::new();
        for name in raw_names {
            if let Some(members) = classifier.spawn_groups.get(&name.to_ascii_lowercase()) {
                expanded_names.extend(members.iter().cloned());
            } else {
                expanded_names.push(name);
            }
        }

        let mut npc_entries = Vec::new();
        let mut monster_entries = Vec::new();
        let mut animal_entries = Vec::new();

        for name in expanded_names {
            if is_non_creature_spawner_object(&name) {
                report.non_target_skipped += 1;
                continue;
            }
            if let Some(res) = resolve_creature(classifier, &name) {
                if res.used_fallback {
                    report.fallback_creature_entries += 1;
                }
                let entry = SpawnEntry::creature(res.body_id, res.display_name);
                match res.class {
                    CreatureClass::Npc => npc_entries.push(entry),
                    CreatureClass::Monster => monster_entries.push(entry),
                    CreatureClass::Animal => animal_entries.push(entry),
                }
            } else {
                report.notices.push(ConvertNotice {
                    source_file: source_file.to_string(),
                    line: point_idx,
                    reason: format!("XML 刷怪點 '{raw_id}' 包含未歸類物件 '{name}'，請人工確認"),
                });
            }
        }

        for facet in &target_facets {
            let Some(z) = validate_coord_and_z(
                source_file,
                point_idx,
                *facet,
                x,
                y,
                z_raw,
                registry,
                report,
            ) else {
                continue;
            };
            let Some((ux, uy)) = to_u16_coords(x, y) else {
                continue;
            };
            let map_id = facet.as_u8();
            let bucket = buckets.facets.entry(map_id).or_default();

            let total_entries = npc_entries.len() + monster_entries.len() + animal_entries.len();
            let split_classes = usize::from(!npc_entries.is_empty())
                + usize::from(!monster_entries.is_empty())
                + usize::from(!animal_entries.is_empty());
            let scaled_count = |class_len: usize, is_npc: bool| -> usize {
                if split_classes <= 1 || total_entries == 0 {
                    return max_count.max(1);
                }
                let proportional = ((max_count * class_len) + (total_entries / 2)) / total_entries;
                let base = proportional.max(1);
                if is_npc {
                    base.min(class_len.max(1))
                } else {
                    base
                }
            };

            if !npc_entries.is_empty() {
                bucket.npcs.push(ConvertedSpawner {
                    spawn_id: format!("servuo_{}_{}_npc", facet.dir_name(), raw_id),
                    map_id,
                    x: ux,
                    y: uy,
                    z,
                    max_count: scaled_count(npc_entries.len(), true),
                    home_range,
                    min_delay_s,
                    max_delay_s,
                    entries: npc_entries.clone(),
                });
            }
            if !monster_entries.is_empty() {
                bucket.monsters.push(ConvertedSpawner {
                    spawn_id: format!("servuo_{}_{}_monster", facet.dir_name(), raw_id),
                    map_id,
                    x: ux,
                    y: uy,
                    z,
                    max_count: scaled_count(monster_entries.len(), false),
                    home_range,
                    min_delay_s,
                    max_delay_s,
                    entries: monster_entries.clone(),
                });
            }
            if !animal_entries.is_empty() {
                bucket.animals.push(ConvertedSpawner {
                    spawn_id: format!("servuo_{}_{}_animal", facet.dir_name(), raw_id),
                    map_id,
                    x: ux,
                    y: uy,
                    z,
                    max_count: scaled_count(animal_entries.len(), false),
                    home_range,
                    min_delay_s,
                    max_delay_s,
                    entries: animal_entries.clone(),
                });
            }
        }
    }
}

fn apply_buckets_to_targets(
    buckets: &ConversionBuckets,
    options: &ServUoConvertOptions,
    report: &mut ServUoConvertReport,
) -> Result<(), ServUoConvertError> {
    // 1) 公共月門樣板（僅保留 PublicMoongate）
    let mut existing_gates: HashSet<(u8, i32, i32)> = HashSet::new();
    let mut existing_gate_lines: BTreeMap<u8, Vec<ConvertedMoongate>> = BTreeMap::new();

    if options.merge_existing && options.moongates_cfg_path.exists() {
        let content = fs::read_to_string(&options.moongates_cfg_path).map_err(|source| {
            ServUoConvertError::Io {
                path: options.moongates_cfg_path.clone(),
                source,
            }
        })?;
        let parsed = parse_cfg_str(&content, 0);
        for entry in parsed.entries {
            if entry.kind == DecoKind::PublicMoongate {
                let z = entry.z.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8;
                if existing_gates.insert((entry.map_id, entry.x, entry.y)) {
                    existing_gate_lines
                        .entry(entry.map_id)
                        .or_default()
                        .push(ConvertedMoongate {
                            map_id: entry.map_id,
                            x: entry.x,
                            y: entry.y,
                            z,
                        });
                }
            }
        }
    }

    let mut moongates_changed = false;
    for (&map_id, gates) in &buckets.moongates {
        for gate in gates {
            if existing_gates.insert((gate.map_id, gate.x, gate.y)) {
                existing_gate_lines
                    .entry(map_id)
                    .or_default()
                    .push(gate.clone());
                *report.moongates_by_facet.entry(map_id).or_insert(0) += 1;
                moongates_changed = true;
            } else {
                report.duplicates_skipped += 1;
            }
        }
    }

    if !options.dry_run && moongates_changed {
        write_text_file(
            &options.moongates_cfg_path,
            &render_moongates_cfg(&existing_gate_lines),
        )?;
        report
            .written_files
            .push(options.moongates_cfg_path.clone());
    }

    // 2) 各大陸十類檔案
    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        let Some(bucket) = buckets.facets.get(&map_id) else {
            continue;
        };
        let stats = report.facets.entry(map_id).or_default();

        // 2.1 doors.cfg
        let doors_path =
            facet_category_path(&options.world_facets_root, facet, WorldFacetCategory::Doors);
        let (merged_doors, added_doors, dup_doors) = merge_deco_items(
            &doors_path,
            facet,
            DecoKind::Door,
            &bucket.doors,
            options.merge_existing,
        )?;
        stats.doors = added_doors;
        report.duplicates_skipped += dup_doors;
        if !options.dry_run && added_doors > 0 {
            write_text_file(&doors_path, &render_facet_doors_cfg(facet, &merged_doors))?;
            report.written_files.push(doors_path);
        }

        // 2.2 signs.cfg
        let signs_path =
            facet_category_path(&options.world_facets_root, facet, WorldFacetCategory::Signs);
        let (merged_signs, added_signs, dup_signs) = merge_deco_items(
            &signs_path,
            facet,
            DecoKind::Sign,
            &bucket.signs,
            options.merge_existing,
        )?;
        stats.signs = added_signs;
        report.duplicates_skipped += dup_signs;
        if !options.dry_run && added_signs > 0 {
            write_text_file(&signs_path, &render_facet_signs_cfg(facet, &merged_signs))?;
            report.written_files.push(signs_path);
        }

        // 2.3 statics.cfg（按大陸獨立存放靜態裝飾）
        if !bucket.statics.is_empty() {
            let mut seen: HashSet<(u16, i32, i32, i8)> = HashSet::new();
            let mut unique_statics = Vec::new();
            for &s in &bucket.statics {
                if seen.insert(s) {
                    unique_statics.push(s);
                } else {
                    report.duplicates_skipped += 1;
                }
            }
            stats.statics = unique_statics.len();
            if !options.dry_run && !unique_statics.is_empty() {
                let statics_path = facet_category_path(
                    &options.world_facets_root,
                    facet,
                    WorldFacetCategory::Statics,
                );
                write_text_file(
                    &statics_path,
                    &render_facet_statics_cfg(facet, &unique_statics),
                )?;
                report.written_files.push(statics_path);
            }
        }

        // 2.4 npcs.toml / monsters.toml / animals.toml
        for (category, incoming, stat_slot) in [
            (WorldFacetCategory::Npcs, &bucket.npcs, &mut stats.npcs),
            (
                WorldFacetCategory::Monsters,
                &bucket.monsters,
                &mut stats.monsters,
            ),
            (
                WorldFacetCategory::Animals,
                &bucket.animals,
                &mut stats.animals,
            ),
        ] {
            let path = facet_category_path(&options.world_facets_root, facet, category);
            let (merged, added, dups) =
                merge_spawners(&path, facet, incoming, options.merge_existing)?;
            *stat_slot = added;
            report.duplicates_skipped += dups;
            if !options.dry_run && added > 0 {
                write_text_file(&path, &render_facet_spawners_toml(facet, category, &merged))?;
                report.written_files.push(path);
            }
        }

        // 2.5 teleporters.toml
        if !bucket.teleporters.is_empty() {
            let mut seen_tp = HashSet::new();
            let mut unique_tp = Vec::new();
            for row in &bucket.teleporters {
                let key = (
                    row.src_x,
                    row.src_y,
                    row.src_z,
                    row.dst_facet.as_u8(),
                    row.dst_x,
                    row.dst_y,
                    row.dst_z,
                );
                if seen_tp.insert(key) {
                    unique_tp.push(row.clone());
                } else {
                    report.duplicates_skipped += 1;
                }
            }
            stats.teleporters = unique_tp.len();
            if !options.dry_run && !unique_tp.is_empty() {
                let tp_path = facet_category_path(
                    &options.world_facets_root,
                    facet,
                    WorldFacetCategory::Teleporters,
                );
                write_text_file(&tp_path, &render_facet_teleporters_toml(facet, &unique_tp))?;
                report.written_files.push(tp_path);
            }
        }

        // 2.6 regions.toml
        if !bucket.regions.is_empty() {
            let mut seen_reg = HashSet::new();
            let mut unique_reg = Vec::new();
            for r in &bucket.regions {
                if seen_reg.insert(r.name.clone()) {
                    unique_reg.push(r.clone());
                } else {
                    report.duplicates_skipped += 1;
                }
            }
            stats.regions = unique_reg.len();
            if !options.dry_run && !unique_reg.is_empty() {
                let reg_path = facet_category_path(
                    &options.world_facets_root,
                    facet,
                    WorldFacetCategory::Regions,
                );
                write_text_file(&reg_path, &render_facet_regions_toml(facet, &unique_reg))?;
                report.written_files.push(reg_path);
            }
        }

        // 2.7 locations.toml
        if !bucket.locations.is_empty() {
            let mut seen_loc = HashSet::new();
            let mut unique_loc = Vec::new();
            for l in &bucket.locations {
                let key = (l.category.clone(), l.name.clone(), l.x, l.y);
                if seen_loc.insert(key) {
                    unique_loc.push(l.clone());
                } else {
                    report.duplicates_skipped += 1;
                }
            }
            stats.locations = unique_loc.len();
            if !options.dry_run && !unique_loc.is_empty() {
                let loc_path = facet_category_path(
                    &options.world_facets_root,
                    facet,
                    WorldFacetCategory::Locations,
                );
                write_text_file(&loc_path, &render_facet_locations_toml(facet, &unique_loc))?;
                report.written_files.push(loc_path);
            }
        }

        // 2.8 harvest_locs.toml
        if !bucket.mining_locs.is_empty() || !bucket.lumber_locs.is_empty() {
            stats.harvest_mining = bucket.mining_locs.len();
            stats.harvest_lumber = bucket.lumber_locs.len();
            if !options.dry_run {
                let harvest_path = facet_category_path(
                    &options.world_facets_root,
                    facet,
                    WorldFacetCategory::HarvestLocs,
                );
                write_text_file(
                    &harvest_path,
                    &render_facet_harvest_toml(facet, &bucket.mining_locs, &bucket.lumber_locs),
                )?;
                report.written_files.push(harvest_path);
            }
        }
    }

    // 3) 全域參考表（data/reference/）
    for (file_name, (content, count)) in &buckets.reference_outputs {
        report.reference_tables.insert(file_name.clone(), *count);
        if !options.dry_run {
            let out_path = options.reference_root.join(file_name);
            write_text_file(&out_path, content)?;
            report.written_files.push(out_path);
        }
    }

    Ok(())
}

fn merge_deco_items(
    path: &Path,
    facet: MapFacet,
    kind: DecoKind,
    incoming: &[ConvertedDecoItem],
    merge_existing: bool,
) -> Result<(Vec<ConvertedDecoItem>, usize, usize), ServUoConvertError> {
    let mut merged = Vec::new();
    let mut seen: HashSet<(u16, i32, i32, i8, Option<String>)> = HashSet::new();

    if merge_existing && path.exists() {
        let content = fs::read_to_string(path).map_err(|source| ServUoConvertError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed = parse_cfg_str(&content, facet.as_u8());
        for entry in parsed.entries {
            if entry.kind == kind && entry.map_id == facet.as_u8() {
                let z = entry.z.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8;
                let key = (entry.item_id, entry.x, entry.y, z, entry.label.clone());
                if seen.insert(key) {
                    merged.push(ConvertedDecoItem {
                        item_id: entry.item_id,
                        x: entry.x,
                        y: entry.y,
                        z,
                        label: entry.label,
                    });
                }
            }
        }
    }

    let mut added = 0usize;
    let mut dups = 0usize;
    for item in incoming {
        let key = (item.item_id, item.x, item.y, item.z, item.label.clone());
        if seen.insert(key) {
            merged.push(item.clone());
            added += 1;
        } else {
            dups += 1;
        }
    }

    Ok((merged, added, dups))
}

fn merge_spawners(
    path: &Path,
    facet: MapFacet,
    incoming: &[ConvertedSpawner],
    merge_existing: bool,
) -> Result<(Vec<ConvertedSpawner>, usize, usize), ServUoConvertError> {
    let mut merged = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    if merge_existing && path.exists() {
        let content = fs::read_to_string(path).map_err(|source| ServUoConvertError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if let Ok(outcome) = parse_spawn_config_for_facet(&content, Some(facet.as_u8())) {
            for def in outcome.definitions {
                if seen_ids.insert(def.spawn_id.clone()) {
                    merged.push(spawner_from_definition(def));
                }
            }
        }
    }

    let mut added = 0usize;
    let mut dups = 0usize;
    for item in incoming {
        if seen_ids.insert(item.spawn_id.clone()) {
            merged.push(item.clone());
            added += 1;
        } else {
            dups += 1;
        }
    }

    Ok((merged, added, dups))
}

fn spawner_from_definition(def: SpawnDefinition) -> ConvertedSpawner {
    ConvertedSpawner {
        spawn_id: def.spawn_id,
        map_id: def.map_id,
        x: def.x,
        y: def.y,
        z: def.z,
        max_count: def.max_count,
        home_range: def.home_range,
        min_delay_s: def.min_delay_s,
        max_delay_s: def.max_delay_s,
        entries: def.entries,
    }
}

fn write_text_file(path: &Path, content: &str) -> Result<(), ServUoConvertError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ServUoConvertError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::write(path, content).map_err(|source| ServUoConvertError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn render_moongates_cfg(gates_by_map: &BTreeMap<u8, Vec<ConvertedMoongate>>) -> String {
    let mut out = String::new();
    out.push_str("# ArdorUO 世界裝飾樣板（僅保留六大面公共月門 PublicMoongate）\n");
    out.push_str("# 本檔由 servuo_import 工具維護／合併，嚴禁混入非公共月門物件。\n\n");
    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        let Some(gates) = gates_by_map.get(&map_id) else {
            continue;
        };
        if gates.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "# ── {} (Map {}) 公共月門 ──\n",
            facet.name(),
            map_id
        ));
        out.push_str(&format!("Map {map_id}\n"));
        for g in gates {
            out.push_str(&format!("PublicMoongate ({}, {}, {})\n", g.x, g.y, g.z));
        }
        out.push('\n');
    }
    out
}

fn render_facet_doors_cfg(facet: MapFacet, doors: &[ConvertedDecoItem]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 建築物門（Building Doors）\n# 檔案：data/world/{}/{}\n\nMap {}\n",
        facet.name(),
        facet.as_u8(),
        facet.dir_name(),
        FACET_DOORS_FILE,
        facet.as_u8()
    ));
    for d in doors {
        out.push_str(&format!(
            "Door 0x{:04X} ({}, {}, {})\n",
            d.item_id, d.x, d.y, d.z
        ));
    }
    out
}

fn render_facet_signs_cfg(facet: MapFacet, signs: &[ConvertedDecoItem]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 商店招牌與地標告示（Shop Signs）\n# 檔案：data/world/{}/{}\n\nMap {}\n",
        facet.name(),
        facet.as_u8(),
        facet.dir_name(),
        FACET_SIGNS_FILE,
        facet.as_u8()
    ));
    for s in signs {
        let label = s.label.as_deref().unwrap_or("Shop Sign").replace('"', "'");
        out.push_str(&format!(
            "Sign 0x{:04X} ({}, {}, {}) \"{}\"\n",
            s.item_id, s.x, s.y, s.z, label
        ));
    }
    out
}

fn render_facet_spawners_toml(
    facet: MapFacet,
    category: WorldFacetCategory,
    spawners: &[ConvertedSpawner],
) -> String {
    let file_name = match category {
        WorldFacetCategory::Npcs => FACET_NPCS_FILE,
        WorldFacetCategory::Monsters => FACET_MONSTERS_FILE,
        WorldFacetCategory::Animals => FACET_ANIMALS_FILE,
        _ => category.file_name(),
    };
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — {}配置\n# 檔案：data/world/{}/{}\n# 設 `enabled = false` 可一鍵停用整個分類載入。\n\nenabled = true\n",
        facet.name(),
        facet.as_u8(),
        category.label(),
        facet.dir_name(),
        file_name
    ));
    if spawners.is_empty() {
        out.push_str("spawners = []\n");
        return out;
    }

    for sp in spawners {
        out.push_str("\n[[spawners]]\n");
        out.push_str(&format!(
            "spawn_id = \"{}\"\n",
            escape_toml_str(&sp.spawn_id)
        ));
        out.push_str(&format!("map_id = {}\n", sp.map_id));
        out.push_str(&format!("x = {}\n", sp.x));
        out.push_str(&format!("y = {}\n", sp.y));
        out.push_str(&format!("z = {}\n", sp.z));
        out.push_str(&format!("max_count = {}\n", sp.max_count));
        out.push_str(&format!("home_range = {}\n", sp.home_range));
        out.push_str(&format!("min_delay_s = {}\n", sp.min_delay_s));
        out.push_str(&format!("max_delay_s = {}\n", sp.max_delay_s));
        for entry in &sp.entries {
            out.push_str("\n[[spawners.entries]]\n");
            out.push_str(&format!("body_id = {}\n", entry.body_id));
            out.push_str(&format!("name = \"{}\"\n", escape_toml_str(&entry.name)));
            if entry.hue != 0 {
                out.push_str(&format!("hue = {}\n", entry.hue));
            }
        }
    }
    out
}

fn escape_toml_str(input: &str) -> String {
    input.replace('\\', "\\\\").replace('"', "\\\"")
}

// ── 刷怪點可讀命名推導、12 位英數去重與批次更名 ─────────────────────

/// 地標回退匹配的最大歐氏距離平方（256 格）
const LOCATION_FALLBACK_MAX_DIST_SQ: i64 = 256 * 256;

/// 重複名稱時插入的英數去重碼長度（12 位 `[0-9a-z]`）
const ALNUM_CODE_LEN: usize = 12;

/// Base36 英數字元表（固定 36 碼，嚴格小寫英數）
const ALNUM_CHARSET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// 地標 `category` 尾段若為下列泛稱，則改取該地標 `name`
const GENERIC_LOCATION_SEGMENTS: &[&str] = &[
    "towns",
    "dungeons",
    "sites",
    "shrines",
    "points of interest",
    "misc",
    "other",
    "islands",
    "champions",
    "moongates",
    "regions",
    "areas",
    "caves",
    "mines",
    "felucca",
    "trammel",
    "ilshenar",
    "malas",
    "tokuno",
    "tokuno islands",
    "ter mur",
];

/// 單筆刷怪點 `spawn_id` 新舊對照紀錄
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnerIdMapping {
    pub facet: String,
    pub category: String,
    pub x: u16,
    pub y: u16,
    pub old_id: String,
    pub new_id: String,
}

/// 批次更名既有 `data/world/<facet>/{npcs,monsters,animals}.toml` 的結果摘要
#[derive(Debug, Default, Clone)]
pub struct SpawnerRenameReport {
    pub scanned_files: usize,
    pub modified_files: Vec<PathBuf>,
    pub total_spawners: usize,
    pub renamed_count: usize,
    pub unchanged_count: usize,
    pub dedup_coded_count: usize,
    pub mappings: Vec<SpawnerIdMapping>,
}

impl SpawnerRenameReport {
    /// 格式化繁體中文更名統計摘要
    #[must_use]
    pub fn format_summary(&self, dry_run: bool) -> String {
        let mode = if dry_run {
            "演練模式（--dry-run，未寫入磁碟）"
        } else {
            "寫入模式（--write，已完成批次更名）"
        };
        let mut out = String::new();
        out.push_str(&format!("=== ServUO 刷怪點命名批次調整報告（{mode}）===\n"));
        out.push_str(&format!("掃描設定檔數：{}\n", self.scanned_files));
        out.push_str(&format!("刷怪點總筆數：{}\n", self.total_spawners));
        out.push_str(&format!(
            "已更名筆數：{}（其中含 12 位去重碼：{}，唯一免加碼：{}）\n",
            self.renamed_count,
            self.dedup_coded_count,
            self.renamed_count.saturating_sub(self.dedup_coded_count)
        ));
        out.push_str(&format!("維持不變筆數：{}\n", self.unchanged_count));
        if !self.modified_files.is_empty() {
            out.push_str(&format!(
                "異動檔案清單（共 {} 檔）：\n",
                self.modified_files.len()
            ));
            for p in &self.modified_files {
                out.push_str(&format!("  - {}\n", p.display()));
            }
        }
        out
    }

    /// 輸出 TSV 格式的新舊 `spawn_id` 對照表
    #[must_use]
    pub fn render_mapping_tsv(&self) -> String {
        let mut out = String::from("facet\tcategory\tx\ty\told_id\tnew_id\n");
        for m in &self.mappings {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                m.facet, m.category, m.x, m.y, m.old_id, m.new_id
            ));
        }
        out
    }
}

#[derive(Debug, Deserialize)]
struct DiskRegionsFile {
    #[serde(default)]
    regions: Vec<DiskRegionEntry>,
}

#[derive(Debug, Deserialize)]
struct DiskRegionEntry {
    name: String,
    #[serde(default = "default_region_priority")]
    priority: i32,
    #[serde(default)]
    rects: Vec<DiskRegionRect>,
}

#[derive(Debug, Deserialize)]
struct DiskRegionRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn default_region_priority() -> i32 {
    50
}

#[derive(Debug, Deserialize)]
struct DiskLocationsFile {
    #[serde(default)]
    locations: Vec<DiskLocationEntry>,
}

#[derive(Debug, Deserialize)]
struct DiskLocationEntry {
    #[serde(default)]
    category: String,
    name: String,
    x: i32,
    y: i32,
}

#[derive(Debug, Clone)]
struct AreaRegion {
    name: String,
    priority: i32,
    rects: Vec<(i32, i32, i32, i32)>,
}

#[derive(Debug, Clone)]
struct AreaLocation {
    category: String,
    name: String,
    x: i32,
    y: i32,
}

/// 單一位面的區域／地標座標查詢表
#[derive(Debug, Default, Clone)]
struct FacetAreaLookup {
    regions: Vec<AreaRegion>,
    locations: Vec<AreaLocation>,
}

impl FacetAreaLookup {
    /// 優先讀取記憶體轉換結果，若為空則回退讀取磁碟上的 `regions.toml` 與 `locations.toml`
    fn load(bucket: Option<&FacetBucket>, world_root: &Path, facet: MapFacet) -> Self {
        let mut regions = Vec::new();
        let mut locations = Vec::new();

        if let Some(b) = bucket {
            if !b.regions.is_empty() {
                regions = b
                    .regions
                    .iter()
                    .map(|r| AreaRegion {
                        name: r.name.clone(),
                        priority: r.priority,
                        rects: r.rects.clone(),
                    })
                    .collect();
            }
            if !b.locations.is_empty() {
                locations = b
                    .locations
                    .iter()
                    .map(|l| AreaLocation {
                        category: l.category.clone(),
                        name: l.name.clone(),
                        x: l.x,
                        y: l.y,
                    })
                    .collect();
            }
        }

        if regions.is_empty() {
            let reg_path = facet_category_path(world_root, facet, WorldFacetCategory::Regions);
            if let Ok(content) = fs::read_to_string(&reg_path)
                && let Ok(parsed) = toml::from_str::<DiskRegionsFile>(&content)
            {
                regions = parsed
                    .regions
                    .into_iter()
                    .map(|r| AreaRegion {
                        name: r.name,
                        priority: r.priority,
                        rects: r
                            .rects
                            .into_iter()
                            .map(|rc| (rc.x, rc.y, rc.width, rc.height))
                            .collect(),
                    })
                    .collect();
            }
        }

        if locations.is_empty() {
            let loc_path = facet_category_path(world_root, facet, WorldFacetCategory::Locations);
            if let Ok(content) = fs::read_to_string(&loc_path)
                && let Ok(parsed) = toml::from_str::<DiskLocationsFile>(&content)
            {
                locations = parsed
                    .locations
                    .into_iter()
                    .map(|l| AreaLocation {
                        category: l.category,
                        name: l.name,
                        x: l.x,
                        y: l.y,
                    })
                    .collect();
            }
        }

        Self { regions, locations }
    }

    /// 依 `(x, y)` 座標推導正規化區域名稱（三層優先序：區域矩形 -> 最近地標 -> `wilderness`）
    fn resolve_area_slug(&self, facet: MapFacet, x: u16, y: u16) -> String {
        let xi = i32::from(x);
        let yi = i32::from(y);

        // 第一層：regions.toml 精確矩形包含比對
        let mut best_region: Option<(u8, i32, i64, &str)> = None;
        for region in &self.regions {
            for &(rx, ry, rw, rh) in &region.rects {
                if rw <= 0 || rh <= 0 {
                    continue;
                }
                if xi >= rx && xi < rx + rw && yi >= ry && yi < ry + rh {
                    let is_generic = u8::from(region.name.eq_ignore_ascii_case("moongates"));
                    let area = i64::from(rw) * i64::from(rh);
                    let candidate = (is_generic, -region.priority, area, region.name.as_str());
                    let is_better = match best_region {
                        None => true,
                        Some(cur) => {
                            (candidate.0, candidate.1, candidate.2) < (cur.0, cur.1, cur.2)
                        }
                    };
                    if is_better {
                        best_region = Some(candidate);
                    }
                    break;
                }
            }
        }

        let raw_area = if let Some((_, _, _, name)) = best_region {
            Some(name.to_string())
        } else {
            // 第二層：locations.toml 最近地標（半徑 <= 256 格）
            let mut best_loc: Option<(i64, &AreaLocation)> = None;
            for loc in &self.locations {
                let dx = i64::from(xi) - i64::from(loc.x);
                let dy = i64::from(yi) - i64::from(loc.y);
                let dist_sq = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
                if dist_sq <= LOCATION_FALLBACK_MAX_DIST_SQ {
                    let is_better = match best_loc {
                        None => true,
                        Some((best_d, _)) => dist_sq < best_d,
                    };
                    if is_better {
                        best_loc = Some((dist_sq, loc));
                    }
                }
            }
            best_loc.map(|(_, loc)| extract_location_area_name(loc))
        };

        let slug = raw_area
            .as_deref()
            .map(normalize_area_slug)
            .unwrap_or_else(|| "wilderness".to_string());

        // 避免出現如 `ter_mur_ter_mur_animal` 這類位面名重複前綴
        if slug == facet.dir_name() {
            "wilderness".to_string()
        } else {
            slug
        }
    }
}

fn extract_location_area_name(loc: &AreaLocation) -> String {
    let last_seg = loc
        .category
        .split('/')
        .map(str::trim)
        .rfind(|s| !s.is_empty());
    if let Some(seg) = last_seg {
        let lower = seg.to_ascii_lowercase();
        if !GENERIC_LOCATION_SEGMENTS.contains(&lower.as_str()) {
            return seg.to_string();
        }
    }
    loc.name.clone()
}

/// 將城鎮／地下城／區域名稱正規化為合法小寫底線識別碼（支援駝峰拆詞與撇號清理）
#[must_use]
pub fn normalize_area_slug(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|&c| c != '\'' && c != '’').collect();
    let chars: Vec<char> = cleaned.chars().collect();
    let mut out = String::with_capacity(cleaned.len() + 4);
    let mut prev_underscore = true;

    for (idx, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && idx > 0 {
                let prev = chars[idx - 1];
                let next_is_lower = chars.get(idx + 1).is_some_and(|n| n.is_ascii_lowercase());
                if (prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_is_lower))
                    && !prev_underscore
                {
                    out.push('_');
                }
            }
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }

    if out.is_empty() {
        "wilderness".to_string()
    } else {
        out
    }
}

/// 依種子與碰撞序號產生固定 12 位小寫英數編碼（`[0-9a-z]{12}`，確定性且零外部依賴）
#[must_use]
pub fn generate_alnum12_code(seed: &str, nonce: u64) -> String {
    const FNV_OFFSET_1: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_OFFSET_2: u64 = 0x8422_2325_cbf2_9ce4;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut h1 = FNV_OFFSET_1;
    let mut h2 = FNV_OFFSET_2;
    for &b in seed.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(FNV_PRIME);
        h2 = h2.wrapping_mul(FNV_PRIME);
        h2 ^= u64::from(b).wrapping_add(0x9e);
    }
    for b in nonce.to_le_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(FNV_PRIME);
        h2 ^= u64::from(b).wrapping_mul(31);
        h2 = h2.wrapping_mul(FNV_PRIME);
    }

    // SplitMix64 終態雪崩混合，確保 12 碼分佈均勻
    let mix = |mut z: u64| -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let mut v1 = mix(h1 ^ nonce.rotate_left(17));
    let mut v2 = mix(h2 ^ h1.rotate_right(23));

    let mut buf = [0u8; ALNUM_CODE_LEN];
    for slot in &mut buf[..6] {
        let idx = (v1 % 36) as usize;
        *slot = ALNUM_CHARSET[idx];
        v1 /= 36;
    }
    for slot in &mut buf[6..] {
        let idx = (v2 % 36) as usize;
        *slot = ALNUM_CHARSET[idx];
        v2 /= 36;
    }

    String::from_utf8_lossy(&buf).into_owned()
}

fn category_slug(category: WorldFacetCategory) -> &'static str {
    match category {
        WorldFacetCategory::Npcs => "npc",
        WorldFacetCategory::Monsters => "monster",
        WorldFacetCategory::Animals => "animal",
        _ => "spawner",
    }
}

/// 轉換管線階段 3：為所有剛轉換的刷怪點指派可讀 `spawn_id` 並完成全量 12 碼去重
fn apply_readable_spawner_ids_to_buckets(
    buckets: &mut ConversionBuckets,
    options: &ServUoConvertOptions,
) {
    let mut lookups: BTreeMap<u8, FacetAreaLookup> = BTreeMap::new();
    let mut existing_ids: HashSet<String> = HashSet::new();

    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        let lookup = FacetAreaLookup::load(
            buckets.facets.get(&map_id),
            &options.world_facets_root,
            facet,
        );
        lookups.insert(map_id, lookup);

        if options.merge_existing {
            for category in [
                WorldFacetCategory::Npcs,
                WorldFacetCategory::Monsters,
                WorldFacetCategory::Animals,
            ] {
                let path = facet_category_path(&options.world_facets_root, facet, category);
                if let Ok(content) = fs::read_to_string(&path)
                    && let Ok(outcome) = parse_spawn_config_for_facet(&content, Some(map_id))
                {
                    for def in outcome.definitions {
                        existing_ids.insert(def.spawn_id);
                    }
                }
            }
        }
    }

    // 先統計本次全量各基礎名稱 `<facet>_<area>_<category>` 的出現次數
    let mut base_counts: HashMap<String, usize> = HashMap::new();
    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        let Some(bucket) = buckets.facets.get(&map_id) else {
            continue;
        };
        let Some(lookup) = lookups.get(&map_id) else {
            continue;
        };
        for (cat, list) in [
            (WorldFacetCategory::Npcs, &bucket.npcs),
            (WorldFacetCategory::Monsters, &bucket.monsters),
            (WorldFacetCategory::Animals, &bucket.animals),
        ] {
            let cat_slug = category_slug(cat);
            for sp in list {
                let area = lookup.resolve_area_slug(facet, sp.x, sp.y);
                let base = format!("{}_{}_{}", facet.dir_name(), area, cat_slug);
                *base_counts.entry(base).or_insert(0) += 1;
            }
        }
    }

    let mut used_ids = existing_ids;
    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        let Some(bucket) = buckets.facets.get_mut(&map_id) else {
            continue;
        };
        let Some(lookup) = lookups.get(&map_id) else {
            continue;
        };
        for (cat, list) in [
            (WorldFacetCategory::Npcs, &mut bucket.npcs),
            (WorldFacetCategory::Monsters, &mut bucket.monsters),
            (WorldFacetCategory::Animals, &mut bucket.animals),
        ] {
            let cat_slug = category_slug(cat);
            for sp in list.iter_mut() {
                let area = lookup.resolve_area_slug(facet, sp.x, sp.y);
                let base = format!("{}_{}_{}", facet.dir_name(), area, cat_slug);
                let count = base_counts.get(&base).copied().unwrap_or(0);

                let new_id = if count == 1 && !used_ids.contains(&base) {
                    used_ids.insert(base.clone());
                    base
                } else {
                    let seed = format!(
                        "{}|{}|{}|{}|{}|{}",
                        facet.dir_name(),
                        cat_slug,
                        sp.x,
                        sp.y,
                        sp.z,
                        sp.spawn_id
                    );
                    let mut nonce = 0u64;
                    loop {
                        let code = generate_alnum12_code(&seed, nonce);
                        let candidate =
                            format!("{}_{}_{}_{}", facet.dir_name(), area, code, cat_slug);
                        if used_ids.insert(candidate.clone()) {
                            break candidate;
                        }
                        nonce = nonce.wrapping_add(1);
                    }
                };
                sp.spawn_id = new_id;
            }
        }
    }
}

/// 對既有的 `data/world/<facet>/{npcs,monsters,animals}.toml` 批次轉換 `servuo_...` 刷怪點識別碼。
///
/// - 僅改名以 `servuo_` 開頭的 `spawn_id`，既有非 `servuo_` 識別碼原樣保留並納入去重集合。
/// - 命名格式：唯一時為 `<位面>_<區域>_<類別>`；重複時為 `<位面>_<區域>_<12位英數編碼>_<類別>`。
pub fn rename_world_spawner_ids(
    world_root: &Path,
    dry_run: bool,
) -> Result<SpawnerRenameReport, ServUoConvertError> {
    let mut report = SpawnerRenameReport::default();

    struct LoadedFile {
        facet: MapFacet,
        category: WorldFacetCategory,
        path: PathBuf,
        spawners: Vec<ConvertedSpawner>,
    }

    let mut lookups: BTreeMap<u8, FacetAreaLookup> = BTreeMap::new();
    let mut loaded_files: Vec<LoadedFile> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    for facet in MapFacet::ALL {
        let map_id = facet.as_u8();
        lookups.insert(map_id, FacetAreaLookup::load(None, world_root, facet));

        for category in [
            WorldFacetCategory::Npcs,
            WorldFacetCategory::Monsters,
            WorldFacetCategory::Animals,
        ] {
            let path = facet_category_path(world_root, facet, category);
            if !path.exists() {
                continue;
            }
            report.scanned_files += 1;
            let content = fs::read_to_string(&path).map_err(|source| ServUoConvertError::Io {
                path: path.clone(),
                source,
            })?;
            let outcome = parse_spawn_config_for_facet(&content, Some(map_id)).map_err(|err| {
                ServUoConvertError::Io {
                    path: path.clone(),
                    source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
                }
            })?;
            let spawners: Vec<ConvertedSpawner> = outcome
                .definitions
                .into_iter()
                .map(spawner_from_definition)
                .collect();

            for sp in &spawners {
                if !sp.spawn_id.starts_with("servuo_") {
                    used_ids.insert(sp.spawn_id.clone());
                }
            }

            loaded_files.push(LoadedFile {
                facet,
                category,
                path,
                spawners,
            });
        }
    }

    // 預先統計所有待更名項目之基礎名稱 `<facet>_<area>_<category>` 次數
    let mut base_counts: HashMap<String, usize> = HashMap::new();
    for file in &loaded_files {
        let Some(lookup) = lookups.get(&file.facet.as_u8()) else {
            continue;
        };
        let cat_slug = category_slug(file.category);
        for sp in &file.spawners {
            if !sp.spawn_id.starts_with("servuo_") {
                continue;
            }
            let area = lookup.resolve_area_slug(file.facet, sp.x, sp.y);
            let base = format!("{}_{}_{}", file.facet.dir_name(), area, cat_slug);
            *base_counts.entry(base).or_insert(0) += 1;
        }
    }

    for file in &mut loaded_files {
        let Some(lookup) = lookups.get(&file.facet.as_u8()) else {
            continue;
        };
        let cat_slug = category_slug(file.category);
        let mut file_changed = false;

        for sp in &mut file.spawners {
            report.total_spawners += 1;
            if !sp.spawn_id.starts_with("servuo_") {
                report.unchanged_count += 1;
                continue;
            }

            let old_id = sp.spawn_id.clone();
            let area = lookup.resolve_area_slug(file.facet, sp.x, sp.y);
            let base = format!("{}_{}_{}", file.facet.dir_name(), area, cat_slug);
            let count = base_counts.get(&base).copied().unwrap_or(0);

            let (new_id, used_code) = if count == 1 && !used_ids.contains(&base) {
                used_ids.insert(base.clone());
                (base, false)
            } else {
                let seed = format!(
                    "{}|{}|{}|{}|{}|{}",
                    file.facet.dir_name(),
                    cat_slug,
                    sp.x,
                    sp.y,
                    sp.z,
                    old_id
                );
                let mut nonce = 0u64;
                let id = loop {
                    let code = generate_alnum12_code(&seed, nonce);
                    let candidate =
                        format!("{}_{}_{}_{}", file.facet.dir_name(), area, code, cat_slug);
                    if used_ids.insert(candidate.clone()) {
                        break candidate;
                    }
                    nonce = nonce.wrapping_add(1);
                };
                (id, true)
            };

            if used_code {
                report.dedup_coded_count += 1;
            }
            sp.spawn_id = new_id.clone();
            report.renamed_count += 1;
            file_changed = true;
            report.mappings.push(SpawnerIdMapping {
                facet: file.facet.dir_name().to_string(),
                category: cat_slug.to_string(),
                x: sp.x,
                y: sp.y,
                old_id,
                new_id,
            });
        }

        if file_changed {
            if !dry_run {
                let rendered =
                    render_facet_spawners_toml(file.facet, file.category, &file.spawners);
                write_text_file(&file.path, &rendered)?;
            }
            report.modified_files.push(file.path.clone());
        }
    }

    Ok(report)
}

/// 刷怪點密度正規化摘要報表（單點上限收斂＋野外治療師空間稀疏）
#[derive(Debug, Default, Clone)]
pub struct SpawnerDensityNormalizeReport {
    pub total_spawners_before: usize,
    pub total_spawners_after: usize,
    pub total_max_count_before: usize,
    pub total_max_count_after: usize,
    pub clamped_spawners: usize,
    pub removed_wandering_healers: usize,
    pub modified_files: Vec<PathBuf>,
}

impl SpawnerDensityNormalizeReport {
    /// 格式化繁體中文摘要報告
    pub fn format_summary(&self, dry_run: bool) -> String {
        let mode = if dry_run {
            "演練模式（dry-run，未寫入檔案）"
        } else {
            "寫入模式"
        };
        format!(
            "=== 刷怪點密度正規化摘要（{mode}）===\n\
             刷怪點總數：{} -> {}（移除過密野外治療師：{}）\n\
             總生成上限（sum max_count）：{} -> {}\n\
             單點上限收斂數量：{}\n\
             異動檔案數：{}",
            self.total_spawners_before,
            self.total_spawners_after,
            self.removed_wandering_healers,
            self.total_max_count_before,
            self.total_max_count_after,
            self.clamped_spawners,
            self.modified_files.len(),
        )
    }
}

/// 對單一大陸、單一分類之刷怪點清單套用野外治療師空間稀疏與單點 `max_count` 收斂。
/// 回傳 `(單點上限收斂數, 移除之過密野外治療師數)`。
fn apply_density_limits_to_spawner_list(
    spawners: &mut Vec<ConvertedSpawner>,
    config: &SpawnerDensityConfig,
) -> (usize, usize) {
    let min_spacing = config.wandering_healer_min_spacing.max(0);
    let mut kept_healers: Vec<(i32, i32)> = Vec::new();
    let mut kept = Vec::with_capacity(spawners.len());
    let mut clamped = 0usize;
    let mut removed_healers = 0usize;

    for mut sp in spawners.drain(..) {
        if is_wandering_healer_spawner(&sp.spawn_id, sp.home_range, &sp.entries) {
            let sx = i32::from(sp.x);
            let sy = i32::from(sp.y);
            let too_close = kept_healers
                .iter()
                .any(|&(hx, hy)| (sx - hx).abs().max((sy - hy).abs()) < min_spacing);
            if too_close {
                removed_healers += 1;
                continue;
            }
            kept_healers.push((sx, sy));
        }

        let new_max =
            clamp_spawner_max_count(&sp.spawn_id, sp.home_range, &sp.entries, sp.max_count);
        if new_max != sp.max_count {
            sp.max_count = new_max;
            clamped += 1;
        }
        kept.push(sp);
    }

    *spawners = kept;
    (clamped, removed_healers)
}

/// 對轉換桶內六大陸之 NPC／怪物／動物刷怪點全面套用密度收斂規則
fn apply_density_limits_to_buckets(buckets: &mut ConversionBuckets, config: &SpawnerDensityConfig) {
    for bucket in buckets.facets.values_mut() {
        let _ = apply_density_limits_to_spawner_list(&mut bucket.npcs, config);
        let _ = apply_density_limits_to_spawner_list(&mut bucket.monsters, config);
        let _ = apply_density_limits_to_spawner_list(&mut bucket.animals, config);
    }
}

/// 掃描既有 `data/world/<facet>/{npcs,monsters,animals}.toml`，批次套用單點上限收斂與野外治療師稀疏過濾
pub fn normalize_world_spawner_density(
    world_facets_root: &Path,
    config: &SpawnerDensityConfig,
    dry_run: bool,
) -> Result<SpawnerDensityNormalizeReport, ServUoConvertError> {
    let categories = [
        WorldFacetCategory::Npcs,
        WorldFacetCategory::Monsters,
        WorldFacetCategory::Animals,
    ];
    let mut report = SpawnerDensityNormalizeReport::default();

    for facet in MapFacet::ALL {
        for category in categories {
            let path = facet_category_path(world_facets_root, facet, category);
            if !path.exists() {
                continue;
            }
            let content = fs::read_to_string(&path).map_err(|source| ServUoConvertError::Io {
                path: path.clone(),
                source,
            })?;
            let parsed =
                parse_spawn_config_for_facet(&content, Some(facet.as_u8())).map_err(|err| {
                    ServUoConvertError::Io {
                        path: path.clone(),
                        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
                    }
                })?;
            let mut spawners: Vec<ConvertedSpawner> = parsed
                .definitions
                .into_iter()
                .map(spawner_from_definition)
                .collect();

            let before_count = spawners.len();
            let before_sum: usize = spawners.iter().map(|s| s.max_count).sum();
            let (clamped, removed_healers) =
                apply_density_limits_to_spawner_list(&mut spawners, config);
            let after_count = spawners.len();
            let after_sum: usize = spawners.iter().map(|s| s.max_count).sum();

            report.total_spawners_before += before_count;
            report.total_spawners_after += after_count;
            report.total_max_count_before += before_sum;
            report.total_max_count_after += after_sum;
            report.clamped_spawners += clamped;
            report.removed_wandering_healers += removed_healers;

            if clamped > 0 || removed_healers > 0 {
                if !dry_run {
                    let rendered = render_facet_spawners_toml(facet, category, &spawners);
                    write_text_file(&path, &rendered)?;
                }
                report.modified_files.push(path);
            }
        }
    }

    Ok(report)
}

// ── 解析與校驗輔助函式 ────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn validate_coord_and_z(
    source_file: &str,
    line_no: usize,
    facet: MapFacet,
    x: i32,
    y: i32,
    z_raw: i32,
    registry: &MapRegistry,
    report: &mut ServUoConvertReport,
) -> Option<i8> {
    if let Err(err) = registry.validate_coord_by_index(facet.as_u8(), x, y) {
        report.notices.push(ConvertNotice {
            source_file: source_file.to_string(),
            line: line_no,
            reason: format!(
                "座標越界或地圖無效（{} @ {}, {}）：{}",
                facet.name(),
                x,
                y,
                err
            ),
        });
        return None;
    }
    match i8::try_from(z_raw) {
        Ok(z) => Some(z),
        Err(_) => {
            report.notices.push(ConvertNotice {
                source_file: source_file.to_string(),
                line: line_no,
                reason: format!(
                    "Z 高度異常（z={z_raw} 超出合理範圍 -128..=127 @ {} {}, {}），已略過",
                    facet.name(),
                    x,
                    y
                ),
            });
            None
        }
    }
}

fn to_u16_coords(x: i32, y: i32) -> Option<(u16, u16)> {
    Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
}

fn strip_cfg_comment(raw: &str) -> &str {
    let mut in_quotes = false;
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            if b == b'#' {
                return &raw[..i];
            }
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                return &raw[..i];
            }
        }
        i += 1;
    }
    raw
}

fn strip_keyword_ci<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let (first, rest) = line.split_once(char::is_whitespace)?;
    if first.eq_ignore_ascii_case(keyword) {
        Some(rest.trim())
    } else {
        None
    }
}

fn looks_like_inline_deco_line(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or_default();
    first.eq_ignore_ascii_case("publicmoongate")
        || first.eq_ignore_ascii_case("door")
        || first.eq_ignore_ascii_case("sign")
        || first.eq_ignore_ascii_case("banker")
        || first.eq_ignore_ascii_case("static")
}

fn parse_facet_token(token: &str) -> Vec<MapFacet> {
    let cleaned = token.trim().trim_matches('"').to_ascii_lowercase();
    if cleaned == "britannia" {
        return vec![MapFacet::Felucca, MapFacet::Trammel];
    }
    parse_single_facet(&cleaned).into_iter().collect()
}

fn parse_servuo_coord_line(line: &str) -> Option<(i32, i32, i32, BTreeMap<String, String>)> {
    let (coords_part, props_part) = if let Some(idx) = line.find('(') {
        (&line[..idx], Some(&line[idx..]))
    } else {
        (line, None)
    };
    let mut parts = coords_part.split_whitespace();
    let x = parts.next()?.parse::<i32>().ok()?;
    let y = parts.next()?.parse::<i32>().ok()?;
    let z = parts.next()?.parse::<i32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let props = props_part.map(parse_paren_props).unwrap_or_default();
    Some((x, y, z, props))
}

fn parse_servuo_block_header(line: &str) -> Option<ServUoBlockHeader> {
    let (head_part, props_part) = if let Some(idx) = line.find('(') {
        (&line[..idx], Some(&line[idx..]))
    } else {
        (line, None)
    };
    let mut parts = head_part.split_whitespace();
    let type_name = parts.next()?.trim();
    if type_name.is_empty() || type_name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let item_id = parts.next().and_then(parse_u16_token);
    let props = props_part.map(parse_paren_props).unwrap_or_default();
    Some(ServUoBlockHeader {
        type_name: type_name.to_string(),
        item_id,
        props,
    })
}

fn parse_paren_props(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(trimmed);

    for pair in split_respecting_quotes(inner, ';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"').to_string();
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

fn split_respecting_quotes(input: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    for (idx, ch) in input.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == delim && !in_quotes {
            out.push(&input[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    out.push(&input[start..]);
    out
}

fn parse_u16_token(token: &str) -> Option<u16> {
    let trimmed = token.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    }
}

fn is_servuo_door_type(ty_lower: &str) -> bool {
    if ty_lower.contains("moongate")
        || ty_lower.contains("resgate")
        || ty_lower.contains("exitgate")
        || ty_lower.contains("doormat")
        || ty_lower.contains("doorway")
    {
        return false;
    }
    ty_lower == "door"
        || ty_lower.contains("door")
        || ty_lower == "irongate"
        || ty_lower == "irongateshort"
        || ty_lower == "darkwoodgate"
        || ty_lower == "lightwoodgate"
        || ty_lower.ends_with("woodgate")
        || ty_lower.ends_with("irongate")
}

fn is_servuo_sign_type(ty_lower: &str) -> bool {
    ty_lower == "sign"
        || ty_lower.ends_with("sign")
        || ty_lower.contains("shopsign")
        || ty_lower.contains("localizedsign")
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim().to_string())
}

/// 解析 XmlSpawner `<Objects2>`（支援 `type:MX=...:OBJ=type2:MX=...`、`OBJ=type` 與逗號／換行分隔）
fn parse_xml_spawner_objects(raw: &str) -> Vec<String> {
    let mut names = Vec::new();
    let normalized = raw.replace(":OBJ=", "\n").replace(":obj=", "\n");
    for segment in normalized.split(['\n', '\r', ',']) {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let body = trimmed
            .strip_prefix("OBJ=")
            .or_else(|| trimmed.strip_prefix("obj="))
            .unwrap_or(trimmed);
        let name = body
            .split([':', '/', ';', ' '])
            .next()
            .map(str::trim)
            .unwrap_or_default();
        if !name.is_empty()
            && !name.starts_with('#')
            && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(name))
        {
            names.push(name.to_string());
        }
    }
    names
}

fn sanitize_id(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == ' ' {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

fn is_non_creature_spawner_object(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.starts_with('{')
        || lower.ends_with('}')
        || lower.chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    lower.contains("chest")
        || lower.contains("barrel")
        || lower.contains("crate")
        || lower.contains("bag")
        || lower.contains("pouch")
        || lower.contains("reagent")
        || lower.contains("trap")
        || lower.contains("door")
        || lower.contains("teleporter")
        || lower.contains("moongate")
        || lower.contains("book")
        || lower.contains("scroll")
        || lower.contains("potion")
        || lower.contains("gold")
        || lower.contains("key")
        || lower.contains("lever")
        || lower.contains("switch")
        || lower.contains("shrine")
        || lower.contains("altar")
        || lower.contains("statue")
        || lower.contains("plant")
        || lower.contains("flower")
        || lower.contains("mushroom")
        || lower.contains("corpse")
        || lower.contains("bone")
        || lower.contains("skull")
        || lower.contains("treasurelevel")
        || lower.contains("ratcamp")
        || lower == "eggs"
        || lower == "pumpkin"
        || lower == "innertorso"
        || lower == "middletorso"
        || lower == "outertorso"
        || lower == "pants"
        || lower == "helm"
        || lower == "outerlegs"
        || lower == "xmlquestnpc"
        || lower == "item"
        || lower == "static"
        || lower == "trades"
        || lower == "britanniawaters"
        || lower == "maceandblade"
        || lower == "lightandmight"
        || lower == "artssection"
        || lower == "naturalist"
        || lower == "foldedsteel"
        || lower == "oilandoubliette"
        || lower == "wizardscompendium"
        || lower == "understandinganimals"
        || lower == "songsofnote"
        || lower == "pasttreasures"
}

fn resolve_creature(
    classifier: &CreatureClassifier,
    type_name: &str,
) -> Option<CreatureResolution> {
    let lower = type_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }

    // 1) 內建精確對照表
    if let Some((class, body_id, display_name)) = exact_creature_mapping(&lower) {
        return Some(CreatureResolution {
            class,
            body_id,
            display_name: display_name.to_string(),
            used_fallback: false,
        });
    }

    // 2) `Data/mobiles.cfg` 學習分類（結合關鍵字推斷外觀，嚴禁再回退成 219 陸行鳥）
    if classifier.mobile_animals.contains(&lower) {
        let body_id = infer_animal_body_by_keyword(&lower).unwrap_or(205);
        return Some(CreatureResolution {
            class: CreatureClass::Animal,
            body_id,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }
    if classifier.mobile_npcs.contains(&lower) {
        return Some(CreatureResolution {
            class: CreatureClass::Npc,
            body_id: 400,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }
    if classifier.mobile_monsters.contains(&lower) {
        let body_id = infer_monster_body_by_keyword(&lower).unwrap_or(50);
        return Some(CreatureResolution {
            class: CreatureClass::Monster,
            body_id,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }

    // 3) 語意關鍵字歸類（當來源未附 mobiles.cfg 或屬擴充資料片生物）
    if lower.contains("vendor")
        || lower.contains("keeper")
        || lower.contains("banker")
        || lower.contains("healer")
        || lower.contains("guard")
        || lower.contains("trainer")
        || lower.contains("merchant")
        || lower.contains("guildmaster")
        || lower.contains("escort")
        || lower.contains("blacksmith")
        || lower.contains("tailor")
        || lower.contains("carpenter")
        || lower.contains("alchemist")
        || lower.contains("baker")
        || lower.contains("butcher")
        || lower.contains("tinker")
        || lower.contains("jeweler")
        || lower.contains("herbalist")
        || lower.contains("provisioner")
        || lower.contains("bowyer")
        || lower.contains("scribe")
        || lower.contains("stablemaster")
        || lower.contains("questgiver")
        || lower.contains("towncrier")
        || lower.contains("architect")
        || lower.contains("cobbler")
        || lower.contains("cook")
        || lower.contains("miller")
        || lower.contains("miner")
        || lower.contains("weaver")
        || lower.contains("barkeep")
        || lower.contains("hairstylist")
        || lower.contains("veterinarian")
        || lower.contains("weaponsmith")
        || lower.contains("armorer")
        || lower.contains("realestbroker")
        || lower.contains("realestatebroker")
        || lower.contains("stonecrafter")
        || lower.contains("farmer")
        || lower.contains("rancher")
        || lower.contains("peasant")
        || lower.contains("hirefighter")
        || lower.contains("hirebard")
        || lower.contains("hiresailor")
        || lower.contains("hiremage")
        || lower.contains("hirethief")
        || lower.contains("hirepaladin")
        || lower.contains("hireranger")
        || lower.contains("waiter")
        || lower.contains("waitress")
        || lower.contains("artist")
        || lower.contains("bride")
        || lower.contains("fisherman")
        || lower.contains("shipwright")
        || lower.contains("mapmaker")
        || lower.contains("tanner")
        || lower.contains("furtrader")
        || lower.contains("beekeeper")
        || lower.contains("seekerofadventure")
        || lower.contains("shepherd")
        || lower.contains("noble")
        || lower.contains("actor")
        || lower.contains("seamstress")
        || lower.contains("barmaid")
        || lower == "emilio"
        || lower == "hawkwind2"
        || lower == "evan"
        || lower == "bard"
        || lower == "harbormaster"
        || lower == "sarakki"
        || lower == "verity"
        || lower == "gabrielpiete"
        || lower == "impresario"
        || lower.starts_with("sir")
    {
        let body_id = if lower.contains("waitress")
            || lower.contains("barmaid")
            || lower.contains("seamstress")
            || lower == "bride"
        {
            401
        } else {
            400
        };
        return Some(CreatureResolution {
            class: CreatureClass::Npc,
            body_id,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }

    if let Some(animal_body) = infer_animal_body_by_keyword(&lower) {
        return Some(CreatureResolution {
            class: CreatureClass::Animal,
            body_id: animal_body,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }

    // 若是在 XmlSpawner 中且已排除非生物物件，當 classifier 已載入 mobiles.cfg 時，其餘擴充生物歸類為怪物
    if !classifier.mobile_monsters.is_empty() {
        let body_id = infer_monster_body_by_keyword(&lower).unwrap_or(50);
        return Some(CreatureResolution {
            class: CreatureClass::Monster,
            body_id,
            display_name: type_name.trim().to_string(),
            used_fallback: true,
        });
    }

    None
}

/// 依動物名稱關鍵字推斷合理 UO Body ID（絕不把非陸行鳥動物映射成 219 陸行鳥）
fn infer_animal_body_by_keyword(lower: &str) -> Option<u16> {
    if lower.contains("giantrat") {
        return Some(215);
    }
    if lower.contains("sewerrat") || lower == "rat" || lower.ends_with("rat") {
        return Some(238);
    }
    if lower.contains("bullfrog") || lower.contains("frog") {
        return Some(81);
    }
    if lower.contains("toad") {
        return Some(80);
    }
    if lower.contains("frenziedostard") {
        return Some(219);
    }
    if lower.contains("desertostard") {
        return Some(210);
    }
    if lower.contains("ostard") {
        return Some(218);
    }
    if lower.contains("cow") {
        return Some(216);
    }
    if lower.contains("bull") {
        return Some(232);
    }
    if lower.contains("sheep") {
        return Some(207);
    }
    if lower.contains("goat") {
        return Some(209);
    }
    if lower.contains("dog") || lower.contains("hound") {
        return Some(217);
    }
    if lower.contains("cat") {
        return Some(201);
    }
    if lower.contains("eagle") {
        return Some(5);
    }
    if lower.contains("chicken") {
        return Some(208);
    }
    if lower.contains("crane") {
        return Some(254);
    }
    if lower.contains("bird") || lower.contains("parrot") {
        return Some(6);
    }
    if lower.contains("horse") || lower.contains("steed") || lower.contains("nightmare") {
        return Some(200);
    }
    if lower.contains("llama") {
        return Some(220);
    }
    if lower.contains("polarbear") {
        return Some(213);
    }
    if lower.contains("grizzly") {
        return Some(212);
    }
    if lower.contains("brownbear") {
        return Some(167);
    }
    if lower.contains("bear") {
        return Some(211);
    }
    if lower.contains("direwolf") {
        return Some(23);
    }
    if lower.contains("greywolf") {
        return Some(25);
    }
    if lower.contains("whitewolf") {
        return Some(34);
    }
    if lower.contains("wolf") {
        return Some(225);
    }
    if lower.contains("hart") {
        return Some(234);
    }
    if lower.contains("hind") || lower.contains("deer") {
        return Some(237);
    }
    if lower.contains("boar") {
        return Some(290);
    }
    if lower.contains("pig") {
        return Some(203);
    }
    if lower.contains("rabbit") {
        return Some(205);
    }
    if lower.contains("alligator") {
        return Some(202);
    }
    if lower.contains("panther") {
        return Some(214);
    }
    if lower.contains("cougar") {
        return Some(63);
    }
    if lower.contains("leopard") {
        return Some(64);
    }
    if lower.contains("walrus") {
        return Some(221);
    }
    if lower.contains("gorilla") {
        return Some(29);
    }
    if lower.contains("dolphin") {
        return Some(151);
    }
    if lower.contains("squirrel") {
        return Some(278);
    }
    if lower.contains("ferret") {
        return Some(279);
    }
    if lower.contains("gaman") {
        return Some(248);
    }
    None
}

/// 依怪物名稱關鍵字推斷合理 UO Body ID
fn infer_monster_body_by_keyword(lower: &str) -> Option<u16> {
    if lower.contains("giantrat") {
        return Some(215);
    }
    if lower.contains("ratman") {
        return Some(42);
    }
    if lower.contains("serpent") {
        return Some(21);
    }
    if lower.contains("snake") {
        return Some(52);
    }
    if lower.contains("slime") || lower.contains("ooze") {
        return Some(51);
    }
    if lower.contains("spider") {
        return Some(28);
    }
    if lower.contains("scorpion") {
        return Some(48);
    }
    if lower.contains("skeleton") || lower.contains("skeletal") || lower.contains("bone") {
        return Some(50);
    }
    if lower.contains("zombie") || lower.contains("ghoul") || lower.contains("mummy") {
        return Some(3);
    }
    if lower.contains("lich") {
        return Some(24);
    }
    if lower.contains("spectre") || lower.contains("wraith") || lower.contains("shade") {
        return Some(26);
    }
    if lower.contains("orc") {
        return Some(17);
    }
    if lower.contains("lizard") {
        return Some(35);
    }
    if lower.contains("troll") {
        return Some(53);
    }
    if lower.contains("ettin") {
        return Some(18);
    }
    if lower.contains("ogre") {
        return Some(1);
    }
    if lower.contains("gargoyle") {
        return Some(4);
    }
    if lower.contains("harpy") {
        return Some(30);
    }
    if lower.contains("gazer") {
        return Some(22);
    }
    if lower.contains("dragon") || lower.contains("wyrm") {
        return Some(12);
    }
    if lower.contains("drake") || lower.contains("wyvern") {
        return Some(60);
    }
    if lower.contains("daemon") || lower.contains("balron") || lower.contains("fiend") {
        return Some(9);
    }
    if lower.contains("elemental") {
        return Some(14);
    }
    if lower.contains("ophidian") {
        return Some(86);
    }
    if lower.contains("terathan") {
        return Some(70);
    }
    if lower.contains("solen") {
        return Some(781);
    }
    if lower.contains("beetle") {
        return Some(242);
    }
    if lower.contains("mongbat") {
        return Some(39);
    }
    if lower.contains("imp") {
        return Some(74);
    }
    if lower.contains("corpser") {
        return Some(8);
    }
    if lower.contains("reaper") {
        return Some(47);
    }
    if lower.contains("wisp") {
        return Some(58);
    }
    None
}

fn exact_creature_mapping(lower: &str) -> Option<(CreatureClass, u16, &'static str)> {
    let m = match lower {
        // NPC
        "banker" | "minter" => (CreatureClass::Npc, 400, "銀行員"),
        "blacksmith" | "armorer" | "weaponsmith" => (CreatureClass::Npc, 400, "鐵匠"),
        "mage" | "mageguildmaster" | "alchemist" => (CreatureClass::Npc, 401, "法師公會供應商"),
        "provisioner" | "baker" | "butcher" | "tailor" | "carpenter" | "tinker" | "innkeeper"
        | "tavernkeeper" | "jeweler" | "herbalist" | "bowyer" | "scribe" => {
            (CreatureClass::Npc, 400, "雜貨商")
        }
        "healer" | "wanderinghealer" => (CreatureClass::Npc, 401, "治療師"),
        "guard" | "townsfolk" | "noble" => (CreatureClass::Npc, 400, "城鎮守衛"),
        "animaltrainer" | "stablemaster" => (CreatureClass::Npc, 400, "馴獸師"),
        // 下水道與洞穴常見生物（對齊 ServUO Scripts/Mobiles 真實 Body ID）
        "giantrat" => (CreatureClass::Monster, 215, "巨鼠"),
        "sewerrat" => (CreatureClass::Animal, 238, "下水道老鼠"),
        "rat" => (CreatureClass::Animal, 238, "老鼠"),
        "bullfrog" => (CreatureClass::Animal, 81, "牛蛙"),
        "gianttoad" => (CreatureClass::Animal, 80, "巨型蟾蜍"),
        "snake" => (CreatureClass::Monster, 52, "毒蛇"),
        "icesnake" => (CreatureClass::Monster, 52, "冰蛇"),
        "lavasnake" => (CreatureClass::Monster, 52, "熔岩蛇"),
        "giantserpent" => (CreatureClass::Monster, 21, "巨蟒"),
        "silverserpent" => (CreatureClass::Monster, 92, "銀蛇"),
        "seaserpent" | "deepseaserpent" => (CreatureClass::Monster, 150, "海蛇"),
        "slime" | "corrosiveslime" | "frostooze" => (CreatureClass::Monster, 51, "史萊姆"),
        // 常見怪物與不死族
        "skeleton" | "skeletalwarrior" => (CreatureClass::Monster, 50, "骷髏"),
        "skeletalknight" => (CreatureClass::Monster, 147, "骷髏騎士"),
        "boneknight" => (CreatureClass::Monster, 57, "白骨騎士"),
        "bonemagi" | "skeletalmage" => (CreatureClass::Monster, 148, "白骨法師"),
        "zombie" => (CreatureClass::Monster, 3, "殭屍"),
        "ghoul" => (CreatureClass::Monster, 153, "食屍鬼"),
        "mummy" => (CreatureClass::Monster, 154, "木乃伊"),
        "rottingcorpse" => (CreatureClass::Monster, 155, "腐屍"),
        "spectre" | "wraith" | "shade" | "bogle" => (CreatureClass::Monster, 26, "幽靈"),
        "lich" => (CreatureClass::Monster, 24, "巫妖"),
        "lichlord" | "ancientlich" => (CreatureClass::Monster, 79, "巫妖領主"),
        "orc" | "orccaptain" => (CreatureClass::Monster, 17, "獸人"),
        "orcishlord" => (CreatureClass::Monster, 138, "獸人領主"),
        "orcishmage" => (CreatureClass::Monster, 140, "獸人法師"),
        "ratman" => (CreatureClass::Monster, 42, "鼠人"),
        "ratmanarcher" => (CreatureClass::Monster, 142, "鼠人弓箭手"),
        "ratmanmage" => (CreatureClass::Monster, 143, "鼠人法師"),
        "lizardman" => (CreatureClass::Monster, 35, "蜥蜴人"),
        "lavalizard" => (CreatureClass::Monster, 206, "熔岩蜥蜴"),
        "ettin" => (CreatureClass::Monster, 18, "雙頭巨人"),
        "troll" | "frosttroll" => (CreatureClass::Monster, 53, "山巨魔"),
        "ogre" => (CreatureClass::Monster, 1, "食人魔"),
        "ogrelord" | "arcticogrelord" => (CreatureClass::Monster, 83, "食人魔領主"),
        "cyclops" => (CreatureClass::Monster, 75, "獨眼巨人"),
        "titan" => (CreatureClass::Monster, 76, "泰坦"),
        "earthelemental" => (CreatureClass::Monster, 14, "土元素"),
        "airelemental" => (CreatureClass::Monster, 13, "氣元素"),
        "fireelemental" => (CreatureClass::Monster, 15, "火元素"),
        "waterelemental" => (CreatureClass::Monster, 16, "水元素"),
        "poisonelemental" => (CreatureClass::Monster, 162, "毒元素"),
        "toxicelemental" => (CreatureClass::Monster, 158, "劇毒元素"),
        "snowelemental" | "iceelemental" => (CreatureClass::Monster, 163, "雪元素"),
        "bloodelemental" => (CreatureClass::Monster, 159, "血元素"),
        "gargoyle" | "firegargoyle" | "stonegargoyle" => (CreatureClass::Monster, 4, "石像鬼"),
        "harpy" | "stoneharpy" => (CreatureClass::Monster, 30, "鷹身女妖"),
        "headlessone" => (CreatureClass::Monster, 31, "無頭怪"),
        "mongbat" | "strongmongbat" => (CreatureClass::Monster, 39, "翼蝠怪"),
        "imp" => (CreatureClass::Monster, 74, "小惡魔"),
        "gazer" => (CreatureClass::Monster, 22, "凝視者"),
        "giantspider" | "frostspider" => (CreatureClass::Monster, 28, "巨型蜘蛛"),
        "dreadspider" => (CreatureClass::Monster, 11, "恐懼蜘蛛"),
        "scorpion" => (CreatureClass::Monster, 48, "巨蠍"),
        "corpser" => (CreatureClass::Monster, 8, "食屍藤"),
        "reaper" => (CreatureClass::Monster, 47, "收割樹人"),
        "wisp" => (CreatureClass::Monster, 58, "精靈光球"),
        "evilmage" | "evilmagelord" => (CreatureClass::Monster, 124, "邪惡法師"),
        "drake" => (CreatureClass::Monster, 60, "亞龍"),
        "wyvern" => (CreatureClass::Monster, 62, "雙足飛龍"),
        "dragon" | "whitewyrm" | "ancientwyrm" | "shadowwyrm" => {
            (CreatureClass::Monster, 12, "巨龍")
        }
        "daemon" | "icefiend" => (CreatureClass::Monster, 9, "惡魔"),
        "balron" => (CreatureClass::Monster, 40, "炎魔"),
        "ophidianwarrior" | "ophidianknight" => (CreatureClass::Monster, 86, "蛇人戰士"),
        "ophidianmage" | "ophidianarchmage" => (CreatureClass::Monster, 85, "蛇人法師"),
        "ophidianmatriarch" => (CreatureClass::Monster, 87, "蛇人女族長"),
        "terathanwarrior" => (CreatureClass::Monster, 70, "泰拉森戰士"),
        "terathandrone" => (CreatureClass::Monster, 71, "泰拉森工蜂"),
        "terathanmatriarch" => (CreatureClass::Monster, 72, "泰拉森女皇"),
        "terathanavenger" => (CreatureClass::Monster, 152, "泰拉森復仇者"),
        "plaguebeast" => (CreatureClass::Monster, 775, "瘟疫巨獸"),
        "plaguespawn" => (CreatureClass::Monster, 14, "瘟疫魔物"),
        "bogling" => (CreatureClass::Monster, 779, "沼澤小鬼"),
        "bogthing" => (CreatureClass::Monster, 780, "沼澤巨怪"),
        "deathwatchbeetle" | "deathwatchbeetlehatchling" => {
            (CreatureClass::Monster, 242, "死鐘甲蟲")
        }
        "hellhound" => (CreatureClass::Monster, 98, "地獄犬"),
        "hellcat" | "predatorhellcat" => (CreatureClass::Monster, 201, "地獄貓"),
        // 動物（對齊 ServUO Scripts/Mobiles 真實 Body ID）
        "cow" => (CreatureClass::Animal, 216, "乳牛"),
        "bull" => (CreatureClass::Animal, 232, "公牛"),
        "sheep" => (CreatureClass::Animal, 207, "綿羊"),
        "goat" | "mountaingoat" => (CreatureClass::Animal, 209, "山羊"),
        "dog" => (CreatureClass::Animal, 217, "野狗"),
        "cat" => (CreatureClass::Animal, 201, "野貓"),
        "timberwolf" => (CreatureClass::Animal, 225, "森林狼"),
        "greywolf" => (CreatureClass::Animal, 25, "灰狼"),
        "direwolf" => (CreatureClass::Animal, 23, "恐狼"),
        "whitewolf" => (CreatureClass::Animal, 34, "雪狼"),
        "blackbear" => (CreatureClass::Animal, 211, "黑熊"),
        "brownbear" => (CreatureClass::Animal, 167, "棕熊"),
        "grizzlybear" => (CreatureClass::Animal, 212, "灰熊"),
        "polarbear" => (CreatureClass::Animal, 213, "北極熊"),
        "bird" => (CreatureClass::Animal, 6, "小鳥"),
        "eagle" => (CreatureClass::Animal, 5, "老鷹"),
        "chicken" => (CreatureClass::Animal, 208, "母雞"),
        "crane" => (CreatureClass::Animal, 254, "鶴"),
        "horse" | "packhorse" => (CreatureClass::Animal, 200, "馬匹"),
        "llama" | "packllama" => (CreatureClass::Animal, 220, "駱馬"),
        "forestostard" => (CreatureClass::Animal, 218, "森林陸行鳥"),
        "desertostard" => (CreatureClass::Animal, 210, "沙漠陸行鳥"),
        "frenziedostard" => (CreatureClass::Animal, 219, "狂暴陸行鳥"),
        "hind" | "deer" => (CreatureClass::Animal, 237, "雌鹿"),
        "greathart" => (CreatureClass::Animal, 234, "雄鹿"),
        "pig" => (CreatureClass::Animal, 203, "豬"),
        "boar" => (CreatureClass::Animal, 290, "野豬"),
        "rabbit" | "jackrabbit" => (CreatureClass::Animal, 205, "兔子"),
        "alligator" => (CreatureClass::Animal, 202, "鱷魚"),
        "panther" => (CreatureClass::Animal, 214, "黑豹"),
        "cougar" => (CreatureClass::Animal, 63, "美洲獅"),
        "snowleopard" => (CreatureClass::Animal, 64, "雪豹"),
        "walrus" => (CreatureClass::Animal, 221, "海象"),
        "gorilla" => (CreatureClass::Animal, 29, "大猩猩"),
        "dolphin" => (CreatureClass::Animal, 151, "海豚"),
        "gaman" => (CreatureClass::Animal, 248, "水牛"),
        _ => return None,
    };
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{AssetManager, MemoryTerrain};
    use crate::core::ecs::systems::spawner::SpawnerComponent;
    use crate::core::ecs::systems::world_objects::{DoorComponent, MoongateComponent};
    use crate::core::item_network::SignComponent;
    use crate::core::world_deco_loader::{DecoImportPolicy, import_decoration_cfg_with_policy};
    use crate::core::world_facet_loader::{
        load_facet_statics_from_dir, load_world_facets_from_dir,
    };
    use bevy_ecs::prelude::World;

    fn test_assets() -> std::sync::Arc<AssetManager> {
        let mem = MemoryTerrain::new()
            .with_flat_map(0, 6144, 4096, 5)
            .with_flat_map(1, 6144, 4096, 5)
            .with_flat_map(2, 2304, 1600, -10)
            .with_flat_map(3, 2560, 2048, -65)
            .with_flat_map(4, 1448, 1448, 25)
            .with_flat_map(5, 1280, 4096, -38);
        AssetManager::from_memory_terrain(mem)
    }

    #[test]
    fn converts_servuo_britannia_cfg_and_xml_spawners_into_ardor_layout_and_loads_cleanly() {
        let dir = tempfile::tempdir().expect("建立臨時目錄");
        let src_britannia = dir.path().join("servuo/Decoration/Britannia");
        let src_malas = dir.path().join("servuo/Decoration/Malas");
        let src_spawns = dir.path().join("servuo/Spawns");
        fs::create_dir_all(&src_britannia).expect("建立 Britannia 目錄");
        fs::create_dir_all(&src_malas).expect("建立 Malas 目錄");
        fs::create_dir_all(&src_spawns).expect("建立 Spawns 目錄");

        fs::write(
            src_britannia.join("britain.cfg"),
            "\
PublicMoongate
1336 1997 5

WoodenDoor 0x06A5 (Facing=WestCW)
1483 1636 0

Sign 0x0E3A (Name=\"Britain Smithy\")
1481 1634 0

Static 0x0A15
1330 1990 0
",
        )
        .expect("寫入 britain.cfg");

        fs::write(
            src_malas.join("luna.cfg"),
            "\
PublicMoongate
1015 527 -65
99999 527 0
1015 527 500
",
        )
        .expect("寫入 luna.cfg");

        fs::write(
            src_spawns.join("trammel_town.xml"),
            r#"<Spawns>
  <Points>
    <Name>trammel_bank</Name>
    <Map>Trammel</Map>
    <CentreX>1438</CentreX>
    <CentreY>1687</CentreY>
    <CentreZ>20</CentreZ>
    <Range>2</Range>
    <MaxCount>1</MaxCount>
    <MinDelay>5</MinDelay>
    <MaxDelay>5</MaxDelay>
    <DelayInSec>False</DelayInSec>
    <Objects2>Banker:MX=1:SB=0</Objects2>
  </Points>
  <Points>
    <Name>trammel_wild</Name>
    <Map>Trammel</Map>
    <CentreX>1600</CentreX>
    <CentreY>1600</CentreY>
    <CentreZ>10</CentreZ>
    <Range>8</Range>
    <MaxCount>3</MaxCount>
    <MinDelay>60</MinDelay>
    <MaxDelay>120</MaxDelay>
    <DelayInSec>True</DelayInSec>
    <Objects2>Skeleton:MX=2:OBJ=Cow:MX=2:OBJ=UnknownMythicBoss:MX=1</Objects2>
  </Points>
</Spawns>"#,
        )
        .expect("寫入 trammel_town.xml");

        let out_moongates = dir.path().join("out/world/public_moongates.cfg");
        let out_world = dir.path().join("out/world");
        let opts = ServUoConvertOptions {
            moongates_cfg_path: out_moongates.clone(),
            world_facets_root: out_world.clone(),
            reference_root: dir.path().join("out/reference"),
            default_facet: None,
            dry_run: false,
            merge_existing: true,
        };

        let report = convert_servuo_source(dir.path().join("servuo"), &opts).expect("轉換應成功");
        assert_eq!(report.scanned_files, 3);
        assert_eq!(report.total_moongates(), 3);
        assert_eq!(report.notices.len(), 3);

        let fel = report.facets.get(&0).expect("Felucca 統計");
        assert_eq!(fel.doors, 1);
        assert_eq!(fel.signs, 1);
        assert_eq!(fel.statics, 1);

        let tram = report.facets.get(&1).expect("Trammel 統計");
        assert_eq!(tram.doors, 1);
        assert_eq!(tram.signs, 1);
        assert_eq!(tram.statics, 1);
        assert_eq!(tram.npcs, 1);
        assert_eq!(tram.monsters, 1);
        assert_eq!(tram.animals, 1);

        let assets = test_assets();
        let mut world = World::new();

        let gate_report = import_decoration_cfg_with_policy(
            &mut world,
            assets.as_ref(),
            &out_moongates,
            DecoImportPolicy::public_moongates_only(),
        )
        .expect("轉換後的月門樣板應可無誤載入");
        assert_eq!(gate_report.spawned, 3);
        assert_eq!(gate_report.rejected_kinds, 0);

        let facet_report =
            load_world_facets_from_dir(&mut world, Some(assets.as_ref()), &out_world);
        assert_eq!(facet_report.total_issues(), 0);
        assert_eq!(world.query::<&MoongateComponent>().iter(&world).count(), 3);
        assert_eq!(world.query::<&DoorComponent>().iter(&world).count(), 2);
        assert_eq!(world.query::<&SignComponent>().iter(&world).count(), 2);
        assert_eq!(world.query::<&SpawnerComponent>().iter(&world).count(), 3);

        let static_rep =
            load_facet_statics_from_dir(&mut world, assets.as_ref(), &out_world, MapFacet::Felucca);
        assert_eq!(static_rep.spawned, 1);
    }

    #[test]
    fn dry_run_does_not_write_any_files() {
        let dir = tempfile::tempdir().expect("建立臨時目錄");
        let src = dir.path().join("servuo/Felucca");
        fs::create_dir_all(&src).expect("建立來源目錄");
        fs::write(src.join("gates.cfg"), "PublicMoongate\n1336 1997 5\n").expect("寫入 cfg");

        let out_moongates = dir.path().join("out/world/public_moongates.cfg");
        let opts = ServUoConvertOptions {
            moongates_cfg_path: out_moongates.clone(),
            world_facets_root: dir.path().join("out/world"),
            reference_root: dir.path().join("out/reference"),
            default_facet: None,
            dry_run: true,
            merge_existing: true,
        };

        let report = convert_servuo_source(&src, &opts).expect("演練應成功");
        assert_eq!(report.total_moongates(), 1);
        assert!(report.written_files.is_empty());
        assert!(!out_moongates.exists());
    }

    #[test]
    fn maps_sewer_creatures_accurately_without_ostard_fallback_and_recognizes_all_door_types() {
        let mut classifier = CreatureClassifier::default();
        classifier.mobile_animals.insert("sewerrat".to_string());
        classifier.mobile_animals.insert("bullfrog".to_string());
        classifier
            .mobile_animals
            .insert("unknowncritter".to_string());
        classifier.mobile_monsters.insert("snake".to_string());

        let giant_rat = resolve_creature(&classifier, "GiantRat").expect("GiantRat 應可解析");
        assert_eq!(giant_rat.body_id, 215);
        assert_ne!(giant_rat.body_id, 219);

        let sewer_rat = resolve_creature(&classifier, "SewerRat").expect("SewerRat 應可解析");
        assert_eq!(sewer_rat.body_id, 238);
        assert_ne!(sewer_rat.body_id, 219);

        let bull_frog = resolve_creature(&classifier, "BullFrog").expect("BullFrog 應可解析");
        assert_eq!(bull_frog.body_id, 81);
        assert_ne!(bull_frog.body_id, 219);

        let snake = resolve_creature(&classifier, "Snake").expect("Snake 應可解析");
        assert_eq!(snake.body_id, 52);
        assert_ne!(snake.body_id, 219);

        let unknown = resolve_creature(&classifier, "UnknownCritter").expect("未知動物應安全回退");
        assert_ne!(unknown.body_id, 219, "未知動物絕不可回退成 219 陸行鳥");

        // 門類型識別（含 Gate 與 SecretStoneDoor1..3，排除傳送門）
        for door_ty in [
            "darkwoodgate",
            "lightwoodgate",
            "irongate",
            "irongateshort",
            "secretstonedoor1",
            "secretstonedoor2",
            "secretstonedoor3",
            "metaldoor2",
            "barredmetaldoor2",
            "wrongbarredmetaldoor",
        ] {
            assert!(is_servuo_door_type(door_ty), "{door_ty} 應被識別為門類型");
        }
        for non_door_ty in ["publicmoongate", "moongate", "resgate", "instanceexitgate"] {
            assert!(
                !is_servuo_door_type(non_door_ty),
                "{non_door_ty} 不應誤判為建築門"
            );
        }
    }

    #[test]
    fn normalizes_area_slugs_and_generates_valid_alnum12_codes() {
        assert_eq!(normalize_area_slug("Royal City"), "royal_city");
        assert_eq!(normalize_area_slug("MedusasLair"), "medusas_lair");
        assert_eq!(normalize_area_slug("TheCitadel"), "the_citadel");
        assert_eq!(normalize_area_slug("Fan Dancer's Dojo"), "fan_dancers_dojo");
        assert_eq!(
            normalize_area_slug("Gravewater Lake [Underwater]"),
            "gravewater_lake_underwater"
        );
        assert_eq!(normalize_area_slug("   ---   "), "wilderness");

        let c1 = generate_alnum12_code("ter_mur|animal|614|1748|48|uuid_a", 0);
        let c2 = generate_alnum12_code("ter_mur|animal|614|1748|48|uuid_a", 0);
        let c3 = generate_alnum12_code("ter_mur|animal|614|1748|48|uuid_b", 0);
        let c4 = generate_alnum12_code("ter_mur|animal|614|1748|48|uuid_a", 1);

        assert_eq!(c1.len(), 12);
        assert!(
            c1.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "編碼僅能包含小寫英數：{c1}"
        );
        assert_eq!(c1, c2, "相同種子與 nonce 應產生一致編碼");
        assert_ne!(c1, c3, "不同種子應產生不同編碼");
        assert_ne!(c1, c4, "不同 nonce 應產生不同編碼");
    }

    #[test]
    fn renames_world_spawner_ids_with_region_location_wilderness_and_12char_dedup() {
        let dir = tempfile::tempdir().expect("建立臨時目錄");
        let ter_mur = dir.path().join("ter_mur");
        fs::create_dir_all(&ter_mur).expect("建立 ter_mur 目錄");

        fs::write(
            ter_mur.join("regions.toml"),
            r#"enabled = true
map_id = 5

[[regions]]
name = "Royal City"
region_type = "TownRegion"
priority = 50
rects = [
  { x = 700, y = 3300, width = 200, height = 250 },
]
"#,
        )
        .expect("寫入 regions.toml");

        fs::write(
            ter_mur.join("locations.toml"),
            r#"enabled = true
map_id = 5

[[locations]]
category = "Ter Mur / Towns / Holy City"
name = "Holy City Moongate"
x = 928
y = 3989
z = -40
"#,
        )
        .expect("寫入 locations.toml");

        fs::write(
            ter_mur.join("animals.toml"),
            r#"enabled = true

[[spawners]]
spawn_id = "servuo_ter_mur_ae7a9f05_bb12_42a0_b1eb_b0750b333255_animal"
map_id = 5
x = 750
y = 3400
z = 0
max_count = 4
home_range = 8
min_delay_s = 60
max_delay_s = 120

[[spawners.entries]]
body_id = 6
name = "TropicalBird"

[[spawners]]
spawn_id = "servuo_ter_mur_99c2b1cd_4d2a_4290_8ffc_97ad64e7129e_animal"
map_id = 5
x = 760
y = 3410
z = 0
max_count = 4
home_range = 8
min_delay_s = 60
max_delay_s = 120

[[spawners.entries]]
body_id = 29
name = "大猩猩"

[[spawners]]
spawn_id = "servuo_ter_mur_ec9e1131_306c_48b9_b875_6129f58b802e_animal"
map_id = 5
x = 940
y = 4000
z = -40
max_count = 2
home_range = 6
min_delay_s = 60
max_delay_s = 120

[[spawners.entries]]
body_id = 6
name = "TropicalBird"

[[spawners]]
spawn_id = "servuo_ter_mur_1bee56ea_0cd1_414d_a7a6_b743d08825f3_animal"
map_id = 5
x = 100
y = 100
z = 0
max_count = 2
home_range = 6
min_delay_s = 60
max_delay_s = 120

[[spawners.entries]]
body_id = 214
name = "黑豹"
"#,
        )
        .expect("寫入 animals.toml");

        let report = rename_world_spawner_ids(dir.path(), false).expect("批次更名應成功");
        assert_eq!(report.total_spawners, 4);
        assert_eq!(report.renamed_count, 4);
        assert_eq!(report.dedup_coded_count, 2);
        assert_eq!(report.modified_files.len(), 1);

        let updated = fs::read_to_string(ter_mur.join("animals.toml")).expect("讀取更新後檔案");
        let parsed =
            parse_spawn_config_for_facet(&updated, Some(5)).expect("更新後設定應可無誤解析");
        let ids: Vec<&str> = parsed
            .definitions
            .iter()
            .map(|d| d.spawn_id.as_str())
            .collect();

        // 前兩筆同屬 Royal City -> 皆插入 12 位英數編碼且互不相同
        assert!(ids[0].starts_with("ter_mur_royal_city_"));
        assert!(ids[0].ends_with("_animal"));
        assert!(ids[1].starts_with("ter_mur_royal_city_"));
        assert!(ids[1].ends_with("_animal"));
        assert_ne!(ids[0], ids[1]);
        let code0 = ids[0]
            .strip_prefix("ter_mur_royal_city_")
            .and_then(|s| s.strip_suffix("_animal"))
            .expect("應含 12 碼前綴後綴");
        assert_eq!(code0.len(), 12);
        assert!(
            code0
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        );

        // 第三筆落在 Holy City 地標 256 格內且唯一 -> 免加 12 碼
        assert_eq!(ids[2], "ter_mur_holy_city_animal");
        // 第四筆遠離區域與地標且唯一 -> wilderness
        assert_eq!(ids[3], "ter_mur_wilderness_animal");
    }

    #[test]
    fn normalizes_spawner_density_and_thins_wandering_healers() {
        let dir = tempfile::tempdir().expect("建立暫存目錄");
        let trammel = dir.path().join("trammel");
        fs::create_dir_all(&trammel).expect("建立 trammel 目錄");

        let animals_toml = r#"enabled = true

[[spawners]]
spawn_id = "trammel_britain_cow_a_animal"
map_id = 1
x = 1319
y = 1810
z = 0
max_count = 25
home_range = 10
min_delay_s = 300
max_delay_s = 600

[[spawners.entries]]
body_id = 231
name = "乳牛"
"#;
        let npcs_toml = r#"enabled = true

[[spawners]]
spawn_id = "trammel_wilderness_h1_npc"
map_id = 1
x = 1000
y = 1000
z = 0
max_count = 2
home_range = 50
min_delay_s = 300
max_delay_s = 600

[[spawners.entries]]
body_id = 401
name = "治療師"

[[spawners]]
spawn_id = "trammel_wilderness_h2_npc"
map_id = 1
x = 1080
y = 1050
z = 0
max_count = 1
home_range = 50
min_delay_s = 300
max_delay_s = 600

[[spawners.entries]]
body_id = 401
name = "治療師"

[[spawners]]
spawn_id = "trammel_britain_clinic_npc"
map_id = 1
x = 1090
y = 1050
z = 0
max_count = 1
home_range = 5
min_delay_s = 300
max_delay_s = 600

[[spawners.entries]]
body_id = 401
name = "治療師"
"#;
        fs::write(trammel.join("animals.toml"), animals_toml).expect("寫入 animals.toml");
        fs::write(trammel.join("npcs.toml"), npcs_toml).expect("寫入 npcs.toml");

        let report =
            normalize_world_spawner_density(dir.path(), &SpawnerDensityConfig::default(), false)
                .expect("密度正規化應成功");

        assert_eq!(
            report.removed_wandering_healers, 1,
            "距離 80 格之第二個野外治療師應被稀疏移除"
        );
        assert_eq!(
            report.clamped_spawners, 2,
            "乳牛 25->3 與野外治療師 2->1 應計入收斂"
        );

        let updated_animals = parse_spawn_config_for_facet(
            &fs::read_to_string(trammel.join("animals.toml")).expect("讀取 animals.toml"),
            Some(1),
        )
        .expect("解析 animals.toml");
        assert_eq!(updated_animals.definitions[0].max_count, 3);

        let updated_npcs = parse_spawn_config_for_facet(
            &fs::read_to_string(trammel.join("npcs.toml")).expect("讀取 npcs.toml"),
            Some(1),
        )
        .expect("解析 npcs.toml");
        assert_eq!(
            updated_npcs.definitions.len(),
            2,
            "應保留 1 位野外治療師 + 1 位城鎮醫館治療師"
        );
        assert_eq!(updated_npcs.definitions[0].max_count, 1);
        assert_eq!(
            updated_npcs.definitions[1].spawn_id,
            "trammel_britain_clinic_npc"
        );
    }
}
