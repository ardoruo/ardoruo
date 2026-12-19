//! 相容 ServUO `Data/Decoration` `.cfg` 語法的世界裝飾冪等匯入器。
//!
//! 支援指令：`Static`、`Door`、`Sign`、`PublicMoongate`、`Banker` 與 `Map` 切換指令。
//! 每筆裝飾以「地圖 + 類型 + ItemID + 座標」雜湊作為冪等鍵，重複匯入（含重啟後
//! 已存在於 ECS 的裝飾實體）不會重複生成。地圖合法性一律透過
//! [`AssetManager::has_terrain_map`] 驗證，無效行僅記錄警告後安全略過。
//!
//! 本模組不觸碰 `rpx.rs` 與 `link_table.rs`。

use bevy_ecs::prelude::*;
use glam::Vec3;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::asset_manager::AssetManager;
use crate::core::ecs::components::{Item, Mobile, NetworkSync, Tag, Transform};
use crate::core::ecs::systems::moongate_catalog::MoongateCatalog;
use crate::core::ecs::systems::world_objects::{DoorComponent, MoongateComponent};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{Banker, ItemLocation, SignComponent};
use crate::core::network_bridge::UoAppearance;

/// 公共月門預設 ItemID
pub const PUBLIC_MOONGATE_ITEM_ID: u16 = 0x0F6C;
/// 告示牌預設 ItemID
pub const SIGN_ITEM_ID: u16 = 0x0E3A;
/// 銀行員 NPC 預設 Body
pub const BANKER_BODY: u16 = 0x0190;
/// 靜態世界裝飾專用序列號起點（ClassicUO Item 區間 `0x4000_0000+`，嚴格避開 `EntityMappingManager::ITEM_SERIAL_START = 0x4100_0000`）
pub const STATIC_DECO_SERIAL_START: u32 = 0x4000_0001;
/// 靜態世界裝飾專用序列號上限（可容納約 1,677 萬筆靜態裝飾）
pub const STATIC_DECO_SERIAL_END: u32 = 0x40FF_FFFF;
/// 靜態世界裝飾空間分塊位移（`1 << 4 = 16` 格為一分塊）
const STATIC_CHUNK_SHIFT: u32 = 4;

/// 判斷序列號是否屬於靜態世界裝飾專用區間
#[must_use]
pub const fn is_static_deco_serial(serial: u32) -> bool {
    serial >= STATIC_DECO_SERIAL_START && serial <= STATIC_DECO_SERIAL_END
}

/// 裝飾類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecoKind {
    /// 靜態物件
    Static,
    /// 門扇
    Door,
    /// 告示牌
    Sign,
    /// 公共月門
    PublicMoongate,
    /// 銀行員 NPC
    Banker,
}

impl DecoKind {
    /// 冪等鍵中的類型標記（保持穩定，勿任意變更）
    fn key_tag(self) -> u8 {
        match self {
            Self::Static => 1,
            Self::Door => 2,
            Self::Sign => 3,
            Self::PublicMoongate => 4,
            Self::Banker => 5,
        }
    }

    /// ECS `Tag` 字串
    fn tag(self) -> &'static str {
        match self {
            Self::Static => "world_deco:static",
            Self::Door => "world_deco:door",
            Self::Sign => "world_deco:sign",
            Self::PublicMoongate => "world_deco:moongate",
            Self::Banker => "world_deco:banker",
        }
    }

    /// 預設 ItemID（`Static`／`Door` 必須顯式指定）
    fn default_item_id(self) -> Option<u16> {
        match self {
            Self::Static | Self::Door => None,
            Self::Sign => Some(SIGN_ITEM_ID),
            Self::PublicMoongate => Some(PUBLIC_MOONGATE_ITEM_ID),
            Self::Banker => Some(BANKER_BODY),
        }
    }
}

/// 單筆裝飾條目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoEntry {
    /// 裝飾類型
    pub kind: DecoKind,
    /// 物品 ItemID（`Banker` 為 Body）
    pub item_id: u16,
    /// X 座標
    pub x: i32,
    /// Y 座標
    pub y: i32,
    /// Z 高度
    pub z: i32,
    /// 地圖 ID
    pub map_id: u8,
    /// 可選顯示文字（告示牌內容等）
    pub label: Option<String>,
}

/// 單行解析結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineAction {
    /// 一筆裝飾
    Entry(DecoEntry),
    /// 切換目前地圖
    SetMap(u8),
}

/// 解析後的有效條目與無效行摘要
#[derive(Debug, Default, Clone)]
pub struct DecoParseOutcome {
    /// 有效裝飾條目
    pub entries: Vec<DecoEntry>,
    /// 無效行 `(行號, 原因)`
    pub issues: Vec<(usize, String)>,
}

/// 匯入報告
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DecoImportReport {
    /// 解析出的有效條目總數
    pub total: usize,
    /// 實際生成實體數
    pub spawned: usize,
    /// 因冪等鍵已存在而略過數
    pub duplicates: usize,
    /// 格式無效行數
    pub invalid_lines: usize,
    /// 地圖未載入或與預期大陸不符而拒絕數
    pub rejected_maps: usize,
    /// 裝飾類型不在允許白名單內而拒絕數
    pub rejected_kinds: usize,
}

/// 世界裝飾匯入過濾策略（用於隔離公共月門樣板與各大陸門扇／招牌設定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoImportPolicy {
    /// 允許匯入的類型過濾（`None` 表示允許全部 `DecoKind`）
    pub allowed_kind: Option<DecoKind>,
    /// 預期所屬地圖 ID（`Some(id)` 時預設地圖為 `id`，且拒絕跨地圖條目）
    pub expected_map_id: Option<u8>,
}

impl DecoImportPolicy {
    /// 允許所有裝飾類型與所有已載入地圖（相容舊行為）
    #[must_use]
    pub const fn all() -> Self {
        Self {
            allowed_kind: None,
            expected_map_id: None,
        }
    }

    /// 僅允許公共月門（用於世界公共月門設定檔 `data/world/public_moongates.cfg`）
    #[must_use]
    pub const fn public_moongates_only() -> Self {
        Self {
            allowed_kind: Some(DecoKind::PublicMoongate),
            expected_map_id: None,
        }
    }

    /// 僅允許指定大陸的建築物門（用於 `data/world/<facet>/doors.cfg`）
    #[must_use]
    pub const fn doors_for_map(map_id: u8) -> Self {
        Self {
            allowed_kind: Some(DecoKind::Door),
            expected_map_id: Some(map_id),
        }
    }

    /// 僅允許指定大陸的商店招牌（用於 `data/world/<facet>/signs.cfg`）
    #[must_use]
    pub const fn signs_for_map(map_id: u8) -> Self {
        Self {
            allowed_kind: Some(DecoKind::Sign),
            expected_map_id: Some(map_id),
        }
    }

    /// 僅允許指定大陸的靜態裝飾物件（用於 `data/world/<facet>/statics.cfg`）
    #[must_use]
    pub const fn statics_for_map(map_id: u8) -> Self {
        Self {
            allowed_kind: Some(DecoKind::Static),
            expected_map_id: Some(map_id),
        }
    }
}

/// 裝飾匯入錯誤（僅檔案 I/O 屬硬錯誤）
#[derive(Debug, Error)]
pub enum DecoError {
    /// 讀取 `.cfg` 檔案失敗
    #[error("讀取世界裝飾設定檔 {path} 失敗: {source}")]
    Io {
        /// 檔案路徑
        path: PathBuf,
        /// 底層 I/O 錯誤
        #[source]
        source: std::io::Error,
    },
}

/// 冪等鍵組件：標記由 `.cfg` 匯入的裝飾實體
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorldDecoKey(pub u64);

/// 已匯入冪等鍵集合（避免同一世界重複匯入）
#[derive(Resource, Debug, Default)]
pub struct WorldDecoRegistry {
    keys: HashSet<u64>,
}

/// 空間分塊索引中的單一靜態世界裝飾條目（輕量結構，不佔用 ECS Entity）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticDecoItem {
    pub serial: u32,
    pub item_id: u16,
    pub x: u16,
    pub y: u16,
    pub z: i8,
    pub map_id: u8,
    pub hue: u16,
}

/// 靜態世界裝飾空間分塊索引（`data/world/<facet>/statics.cfg` 全量載入容器）
///
/// 以 `(map_id, x >> 4, y >> 4)` 進行 16×16 磚塊分桶，讓六大面 9 萬餘筆靜態裝飾
/// 啟動全量載入且零 ECS Tick 負擔，並支援 $O(\text{AOI})$ 視野查詢與 `0x1A`/`0x1D` 同步。
#[derive(Resource, Debug, Clone)]
pub struct WorldStaticsIndex {
    chunks: HashMap<(u8, u16, u16), Vec<StaticDecoItem>>,
    keys: HashSet<u64>,
    per_map_counts: HashMap<u8, usize>,
    next_serial: u32,
    total_count: usize,
}

impl Default for WorldStaticsIndex {
    fn default() -> Self {
        Self {
            chunks: HashMap::new(),
            keys: HashSet::new(),
            per_map_counts: HashMap::new(),
            next_serial: STATIC_DECO_SERIAL_START,
            total_count: 0,
        }
    }
}

impl WorldStaticsIndex {
    /// 已索引之靜態裝飾總數
    #[must_use]
    pub const fn len(&self) -> usize {
        self.total_count
    }

    /// 是否尚未載入任何靜態裝飾
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total_count == 0
    }

    /// 查詢指定大陸已載入之靜態裝飾數
    #[must_use]
    pub fn count_for_map(&self, map_id: u8) -> usize {
        self.per_map_counts.get(&map_id).copied().unwrap_or(0)
    }

    /// 冪等插入單筆靜態裝飾（重複鍵或序列號耗盡時回傳 `false`）
    #[allow(clippy::too_many_arguments)]
    pub fn insert_if_absent(
        &mut self,
        key: u64,
        map_id: u8,
        item_id: u16,
        x: u16,
        y: u16,
        z: i8,
        hue: u16,
    ) -> bool {
        if self.next_serial > STATIC_DECO_SERIAL_END {
            return false;
        }
        if !self.keys.insert(key) {
            return false;
        }
        let serial = self.next_serial;
        self.next_serial = self.next_serial.saturating_add(1);

        let chunk_key = (map_id, x >> STATIC_CHUNK_SHIFT, y >> STATIC_CHUNK_SHIFT);
        self.chunks
            .entry(chunk_key)
            .or_default()
            .push(StaticDecoItem {
                serial,
                item_id,
                x,
                y,
                z,
                map_id,
                hue,
            });
        *self.per_map_counts.entry(map_id).or_insert(0) += 1;
        self.total_count += 1;
        true
    }

    /// 以空間分塊查詢指定中心點 AOI 半徑內的所有靜態裝飾（Chebyshev 距離 `<= radius`）
    #[must_use]
    pub fn query_aoi(
        &self,
        map_id: u8,
        center_x: i32,
        center_y: i32,
        radius: i32,
    ) -> Vec<StaticDecoItem> {
        if self.total_count == 0 || radius < 0 {
            return Vec::new();
        }
        let min_x = center_x.saturating_sub(radius).max(0) as u16;
        let max_x = center_x
            .saturating_add(radius)
            .clamp(0, i32::from(u16::MAX)) as u16;
        let min_y = center_y.saturating_sub(radius).max(0) as u16;
        let max_y = center_y
            .saturating_add(radius)
            .clamp(0, i32::from(u16::MAX)) as u16;

        let min_cx = min_x >> STATIC_CHUNK_SHIFT;
        let max_cx = max_x >> STATIC_CHUNK_SHIFT;
        let min_cy = min_y >> STATIC_CHUNK_SHIFT;
        let max_cy = max_y >> STATIC_CHUNK_SHIFT;

        let mut results = Vec::new();
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                if let Some(items) = self.chunks.get(&(map_id, cx, cy)) {
                    for &item in items {
                        let dx = (i32::from(item.x) - center_x).abs();
                        let dy = (i32::from(item.y) - center_y).abs();
                        if dx <= radius && dy <= radius {
                            results.push(item);
                        }
                    }
                }
            }
        }
        results
    }
}

/// 讀取並將 `.cfg` 靜態裝飾載入至 [`WorldStaticsIndex`]（冪等、零 ECS Entity 開銷）
pub fn import_statics_cfg_to_index(
    world: &mut World,
    assets: &AssetManager,
    cfg_path: impl AsRef<Path>,
    expected_map_id: Option<u8>,
) -> Result<DecoImportReport, DecoError> {
    let path = cfg_path.as_ref();
    let content = std::fs::read_to_string(path).map_err(|source| DecoError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let default_map = expected_map_id.unwrap_or(0);
    let report = import_statics_str_to_index(world, assets, &content, default_map, expected_map_id);
    info!(
        "靜態裝飾索引載入 {}：總計 {}、新增 {}、重複略過 {}、無效行 {}、拒絕地圖 {}、拒絕類型 {}",
        path.display(),
        report.total,
        report.spawned,
        report.duplicates,
        report.invalid_lines,
        report.rejected_maps,
        report.rejected_kinds
    );
    Ok(report)
}

/// 解析並將 `.cfg` 內容中的 `Static` 條目載入至 [`WorldStaticsIndex`]（冪等）
pub fn import_statics_str_to_index(
    world: &mut World,
    assets: &AssetManager,
    content: &str,
    default_map: u8,
    expected_map_id: Option<u8>,
) -> DecoImportReport {
    let outcome = parse_cfg_str(content, default_map);
    world.init_resource::<WorldStaticsIndex>();

    let mut report = DecoImportReport {
        total: outcome.entries.len(),
        invalid_lines: outcome.issues.len(),
        ..DecoImportReport::default()
    };
    for (line_no, reason) in &outcome.issues {
        warn!(
            "靜態世界裝飾設定第 {} 行格式無效（{}），已略過",
            line_no, reason
        );
    }

    let mut index = world.resource_mut::<WorldStaticsIndex>();
    for entry in &outcome.entries {
        if entry.kind != DecoKind::Static {
            warn!(
                "靜態裝飾檔包含非 Static 條目（{} @ map={}, {}, {}, {}），已略過",
                entry.kind.tag(),
                entry.map_id,
                entry.x,
                entry.y,
                entry.z
            );
            report.rejected_kinds += 1;
            continue;
        }
        if let Some(expected_map) = expected_map_id
            && entry.map_id != expected_map
        {
            warn!(
                "靜態裝飾條目地圖與所屬大陸不符（預期 map={}，實際 map={} @ {}, {}, {}），已略過",
                expected_map, entry.map_id, entry.x, entry.y, entry.z
            );
            report.rejected_maps += 1;
            continue;
        }
        if !assets.has_terrain_map(entry.map_id) {
            report.rejected_maps += 1;
            continue;
        }
        let (Ok(ux), Ok(uy)) = (u16::try_from(entry.x), u16::try_from(entry.y)) else {
            report.invalid_lines += 1;
            continue;
        };
        // 靜態裝飾（壁燈、牆飾、桌上物件等）於設定檔中已具精確世界 Z，
        // 不可套用生物用的 resolve_spawn_z，否則牆面裝飾會大量觸發無可站立表面警告且高度錯位。
        let resolved_z = entry.z.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8;
        let key = idempotency_key(entry);
        assets.register_deco_obstacle(entry.map_id, ux, uy, resolved_z, entry.item_id);
        if index.insert_if_absent(key, entry.map_id, entry.item_id, ux, uy, resolved_z, 0) {
            report.spawned += 1;
        } else {
            report.duplicates += 1;
        }
    }

    report
}

/// 以 FNV-1a 64 計算「地圖 + 類型 + ItemID + 座標」雜湊（跨行程穩定）
pub fn idempotency_key(entry: &DecoEntry) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    };
    feed(&[entry.map_id, entry.kind.key_tag()]);
    feed(&entry.item_id.to_le_bytes());
    feed(&entry.x.to_le_bytes());
    feed(&entry.y.to_le_bytes());
    feed(&entry.z.to_le_bytes());
    if let Some(label) = &entry.label {
        feed(label.as_bytes());
    }
    hash
}

/// 讀取並匯入指定 `.cfg` 檔案（預設地圖 0，可用 `Map` 指令覆寫）
pub fn import_decoration_cfg(
    world: &mut World,
    assets: &AssetManager,
    cfg_path: impl AsRef<Path>,
) -> Result<DecoImportReport, DecoError> {
    import_decoration_cfg_with_policy(world, assets, cfg_path, DecoImportPolicy::all())
}

/// 依指定 [`DecoImportPolicy`] 讀取並匯入 `.cfg` 檔案
pub fn import_decoration_cfg_with_policy(
    world: &mut World,
    assets: &AssetManager,
    cfg_path: impl AsRef<Path>,
    policy: DecoImportPolicy,
) -> Result<DecoImportReport, DecoError> {
    let path = cfg_path.as_ref();
    let content = std::fs::read_to_string(path).map_err(|source| DecoError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let default_map = policy.expected_map_id.unwrap_or(0);
    let report = import_decoration_str_with_policy(world, assets, &content, default_map, policy);

    if report.invalid_lines > 0 {
        warn!(
            "世界裝飾設定 {} 有 {} 行無效，已安全略過",
            path.display(),
            report.invalid_lines
        );
    }
    if report.rejected_kinds > 0 {
        warn!(
            "世界裝飾設定 {} 有 {} 筆非允許類型條目，已安全略過",
            path.display(),
            report.rejected_kinds
        );
    }
    info!(
        "世界裝飾匯入完成（{}）: 條目={}, 生成={}, 重複略過={}, 無效行={}, 地圖拒絕={}, 類型拒絕={}",
        path.display(),
        report.total,
        report.spawned,
        report.duplicates,
        report.invalid_lines,
        report.rejected_maps,
        report.rejected_kinds
    );

    Ok(report)
}

/// 解析並匯入 `.cfg` 內容（供測試與無檔案場景使用）
pub fn import_decoration_str(
    world: &mut World,
    assets: &AssetManager,
    content: &str,
    default_map: u8,
) -> DecoImportReport {
    import_decoration_str_with_policy(world, assets, content, default_map, DecoImportPolicy::all())
}

/// 依指定 [`DecoImportPolicy`] 解析並匯入 `.cfg` 內容
pub fn import_decoration_str_with_policy(
    world: &mut World,
    assets: &AssetManager,
    content: &str,
    default_map: u8,
    policy: DecoImportPolicy,
) -> DecoImportReport {
    let outcome = parse_cfg_str(content, default_map);

    if world.get_resource::<WorldDecoRegistry>().is_none() {
        world.insert_resource(WorldDecoRegistry::default());
    }
    world.register_component::<WorldDecoKey>();

    // 收集 ECS 中既有裝飾鍵，確保重啟後重新載入的實體也不會重複生成
    let mut seen: HashSet<u64> = {
        let mut query = world.query::<&WorldDecoKey>();
        query.iter(world).map(|key| key.0).collect()
    };
    if let Some(registry) = world.get_resource::<WorldDecoRegistry>() {
        seen.extend(registry.keys.iter().copied());
    }

    let mut report = DecoImportReport {
        total: outcome.entries.len(),
        invalid_lines: outcome.issues.len(),
        ..DecoImportReport::default()
    };
    for (line_no, reason) in &outcome.issues {
        warn!(
            "世界裝飾設定第 {} 行格式無效（{}），已略過",
            line_no, reason
        );
    }

    for entry in &outcome.entries {
        if let Some(expected_kind) = policy.allowed_kind
            && entry.kind != expected_kind
        {
            warn!(
                "世界裝飾條目類型不符策略（允許={}，實際={} @ map={}, {}, {}, {}），已略過",
                expected_kind.tag(),
                entry.kind.tag(),
                entry.map_id,
                entry.x,
                entry.y,
                entry.z
            );
            report.rejected_kinds += 1;
            continue;
        }

        if let Some(expected_map) = policy.expected_map_id
            && entry.map_id != expected_map
        {
            warn!(
                "世界裝飾條目地圖與所屬大陸不符（預期 map={}，實際 map={}，{} @ {}, {}, {}），已略過",
                expected_map,
                entry.map_id,
                entry.kind.tag(),
                entry.x,
                entry.y,
                entry.z
            );
            report.rejected_maps += 1;
            continue;
        }

        if !assets.has_terrain_map(entry.map_id) {
            warn!(
                "世界裝飾地圖 {} 未載入（{} @ {}, {}, {}），已略過",
                entry.map_id,
                entry.kind.tag(),
                entry.x,
                entry.y,
                entry.z
            );
            report.rejected_maps += 1;
            continue;
        }

        let key = idempotency_key(entry);
        if !seen.insert(key) {
            report.duplicates += 1;
            debug!(
                "世界裝飾已存在，略過（{} @ {}, {}, {}）",
                entry.kind.tag(),
                entry.x,
                entry.y,
                entry.z
            );
            continue;
        }

        spawn_deco_entity(world, assets, entry, key);
        report.spawned += 1;
    }

    if let Some(mut registry) = world.get_resource_mut::<WorldDecoRegistry>() {
        registry.keys.extend(seen);
    }

    report
}

/// 依公共月門 Rhai 目錄（`scripts/world/moongates.rhai`）補齊世界中缺少的公共月門實體（冪等）。
///
/// 若某目的地座標 `(map_id, x, y)` 已存在公開 `MoongateComponent`（無論來源為 `.cfg` 或既有存檔），
/// 則安全略過不重複生成；缺失點位會透過 [`AssetManager::resolve_spawn_z`] 對齊地形與靜態高度，
/// 確保各大陸城鎮／神殿落點皆具備可互動返回月門。
pub fn sync_public_moongates_from_catalog(
    world: &mut World,
    assets: &AssetManager,
    catalog: &MoongateCatalog,
) -> usize {
    if world.get_resource::<WorldDecoRegistry>().is_none() {
        world.insert_resource(WorldDecoRegistry::default());
    }
    world.register_component::<WorldDecoKey>();

    let existing_gates: HashSet<(u8, i32, i32)> = {
        let mut query = world.query::<(&Transform, &MoongateComponent)>();
        query
            .iter(world)
            .filter(|(_, gate)| gate.is_public)
            .map(|(transform, _)| {
                (
                    transform.map_id,
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                )
            })
            .collect()
    };

    let mut seen_coords = existing_gates;
    let mut new_keys = Vec::new();
    let mut spawned = 0usize;

    for facet in catalog.facets() {
        for dest in &facet.gates {
            if !assets.has_terrain_map(dest.map_id) {
                warn!(
                    "公共月門目錄同步：地圖 {} 未載入（{} @ {}, {}, {}），已略過",
                    dest.map_id, dest.name, dest.x, dest.y, dest.z
                );
                continue;
            }

            let coord = (dest.map_id, i32::from(dest.x), i32::from(dest.y));
            if !seen_coords.insert(coord) {
                continue;
            }

            let entry = DecoEntry {
                kind: DecoKind::PublicMoongate,
                item_id: PUBLIC_MOONGATE_ITEM_ID,
                x: coord.1,
                y: coord.2,
                z: i32::from(dest.z),
                map_id: dest.map_id,
                label: Some(dest.name.clone()),
            };
            let key = idempotency_key(&entry);
            spawn_deco_entity(world, assets, &entry, key);
            new_keys.push(key);
            spawned += 1;
        }
    }

    if let Some(mut registry) = world.get_resource_mut::<WorldDecoRegistry>() {
        registry.keys.extend(new_keys);
    }

    if spawned > 0 {
        info!("🚪 已依公共月門目錄自動補齊 {} 座缺漏公共月門實體", spawned);
    }

    spawned
}

fn spawn_deco_entity(world: &mut World, assets: &AssetManager, entry: &DecoEntry, key: u64) {
    let resolved_z = if let (Ok(ux), Ok(uy)) = (u16::try_from(entry.x), u16::try_from(entry.y)) {
        let fallback_z = entry.z.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8;
        match entry.kind {
            // 靜態裝飾保留檔案精確高度，避免被地面覆寫或對牆體座標誤報無可站立表面警告
            DecoKind::Static => entry.z,
            // 招牌若已有明確非零高度（例如掛於牆面或門楣）直接保留；z=0 樣板則靜默嘗試貼地
            DecoKind::Sign => {
                if entry.z != 0 {
                    entry.z
                } else {
                    assets
                        .try_resolve_spawn_z(entry.map_id, ux, uy, fallback_z)
                        .map(i32::from)
                        .unwrap_or(entry.z)
                }
            }
            // 門扇靜默嘗試對齊門檻表面，若門框格點受牆體遮擋則安全保留原始 Z 不洗版警告
            DecoKind::Door => assets
                .try_resolve_spawn_z(entry.map_id, ux, uy, fallback_z)
                .map(i32::from)
                .unwrap_or(entry.z),
            DecoKind::PublicMoongate | DecoKind::Banker => {
                i32::from(assets.resolve_spawn_z(entry.map_id, ux, uy, fallback_z))
            }
        }
    } else {
        entry.z
    };
    let transform = Transform::new(
        Vec3::new(entry.x as f32, entry.y as f32, resolved_z as f32),
        entry.map_id,
        0,
    );
    let tag = Tag(entry.kind.tag().to_string());

    if entry.kind == DecoKind::Banker {
        let mut rng = rand::thread_rng();
        let (body_type, hue, equip_specs) =
            crate::core::ecs::systems::spawner::build_varied_humanoid_appearance(
                BANKER_BODY,
                0,
                "world_deco_banker",
                "銀行員",
                &mut rng,
            );
        let npc_name = crate::core::ecs::systems::spawner::generate_npc_display_name(
            body_type,
            "world_deco_banker",
            "銀行員",
            &mut rng,
        );
        let mobile = Mobile {
            name_mod: Some(npc_name),
            ..Mobile::default()
        };
        let appearance = UoAppearance {
            body_type,
            hue,
            notoriety: 1,
            ..UoAppearance::default()
        };
        let entity = world
            .spawn((
                transform,
                mobile,
                appearance,
                Banker,
                WorldDecoKey(key),
                tag,
                NetworkSync::default(),
            ))
            .id();
        world.init_resource::<EntityMappingManager>();
        let serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(entity);
        world.entity_mut(entity).insert(NetworkSerial::new(serial));
        crate::core::ecs::systems::spawner::attach_npc_equipment(world, entity, &equip_specs);
        return;
    }

    let name = resolve_deco_display_name(entry.kind, entry.label.as_deref());
    let mut item = Item::new(entry.item_id, &name);
    item.movable = false;

    let entity = world
        .spawn((
            transform,
            item,
            ItemLocation::Ground,
            WorldDecoKey(key),
            tag,
            NetworkSync::default(),
        ))
        .id();

    match entry.kind {
        DecoKind::PublicMoongate => {
            world.entity_mut(entity).insert(MoongateComponent {
                facet_targets: Vec::new(),
                is_public: true,
                target_pos: None,
            });
        }
        DecoKind::Door => {
            let (open_id, open_offset_dx, open_offset_dy) =
                crate::core::world_door_generator::infer_door_open_spec(entry.item_id);
            world.entity_mut(entity).insert(DoorComponent {
                closed_id: entry.item_id,
                open_id,
                open_offset_dx,
                open_offset_dy,
                is_open: false,
                locked: false,
                lock_id: 0,
                key_id: 0,
                auto_close_at: None,
            });
        }
        DecoKind::Sign => {
            world.entity_mut(entity).insert(SignComponent {
                title: "告示牌".to_string(),
                body: entry.label.clone().unwrap_or_default(),
            });
        }
        DecoKind::Static | DecoKind::Banker => {}
    }

    world.init_resource::<EntityMappingManager>();
    let serial = world
        .resource_mut::<EntityMappingManager>()
        .register_item(entity);
    world.entity_mut(entity).insert(NetworkSerial::new(serial));
}

/// 解析整份 `.cfg` 內容
pub fn parse_cfg_str(content: &str, default_map: u8) -> DecoParseOutcome {
    let mut outcome = DecoParseOutcome::default();
    let mut current_map = default_map;

    for (index, raw_line) in content.lines().enumerate() {
        match parse_deco_line(raw_line, current_map) {
            Ok(Some(LineAction::Entry(entry))) => outcome.entries.push(entry),
            Ok(Some(LineAction::SetMap(map_id))) => current_map = map_id,
            Ok(None) => {}
            Err(reason) => outcome.issues.push((index + 1, reason)),
        }
    }

    outcome
}

/// 解析單行（`Ok(None)` 表示空行或整行註解）
pub fn parse_deco_line(raw: &str, current_map: u8) -> Result<Option<LineAction>, String> {
    let line = strip_comment(raw).trim();
    if line.is_empty() {
        return Ok(None);
    }

    let (keyword, rest) = match line.split_once(char::is_whitespace) {
        Some((keyword, rest)) => (keyword, rest.trim()),
        None => (line, ""),
    };

    if keyword.eq_ignore_ascii_case("map") {
        let map_token = rest.trim_start_matches('=').trim();
        if map_token.is_empty() {
            return Err("Map 指令缺少地圖 ID".to_string());
        }
        let map_id =
            parse_u32(map_token).ok_or_else(|| format!("Map 地圖 ID 無效: {}", map_token))?;
        let map_id =
            u8::try_from(map_id).map_err(|_| format!("Map 地圖 ID 超出 u8 範圍: {}", map_id))?;
        return Ok(Some(LineAction::SetMap(map_id)));
    }

    let kind = if keyword.eq_ignore_ascii_case("static") {
        DecoKind::Static
    } else if keyword.eq_ignore_ascii_case("door") {
        DecoKind::Door
    } else if keyword.eq_ignore_ascii_case("sign") {
        DecoKind::Sign
    } else if keyword.eq_ignore_ascii_case("publicmoongate")
        || keyword.eq_ignore_ascii_case("moongate")
    {
        DecoKind::PublicMoongate
    } else if keyword.eq_ignore_ascii_case("banker") {
        DecoKind::Banker
    } else {
        return Err(format!("未知裝飾指令: {}", keyword));
    };

    let open = rest
        .find('(')
        .ok_or_else(|| format!("{} 缺少座標群組", keyword))?;
    let close = rest[open + 1..]
        .find(')')
        .map(|offset| open + 1 + offset)
        .ok_or_else(|| format!("{} 座標群組缺少 ')'", keyword))?;

    let (x, y, z) = parse_coords(&rest[open + 1..close])?;

    let prefix = rest[..open].trim();
    let item_id = if prefix.is_empty() {
        kind.default_item_id()
            .ok_or_else(|| format!("{} 缺少 ItemID", keyword))?
    } else {
        let raw_id =
            parse_u32(prefix).ok_or_else(|| format!("{} 的 ItemID 無效: {}", keyword, prefix))?;
        u16::try_from(raw_id)
            .map_err(|_| format!("{} 的 ItemID 超出 u16 範圍: {}", keyword, raw_id))?
    };

    let trailing = rest[close + 1..].trim();
    let (label, map_override) = parse_trailing(trailing)?;
    let map_id = map_override.unwrap_or(current_map);

    Ok(Some(LineAction::Entry(DecoEntry {
        kind,
        item_id,
        x,
        y,
        z,
        map_id,
        label,
    })))
}

/// 移除尾端 `#` + 純數字（Cliloc 編號殘留，例如 `店名#1016093`）
fn strip_cliloc_suffix(raw: &str) -> &str {
    let mut current = raw.trim();
    // 支援半形 `#` 與全形 `＃`，並可連續剝除多個尾端編號
    while let Some(pos) = current.rfind(['#', '＃']) {
        let marker_len = current[pos..].chars().next().map_or(1, char::len_utf8);
        let digits = current[pos + marker_len..].trim();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        current = current[..pos].trim_end();
    }
    current.trim()
}

/// 解析裝飾物件的玩家可見名稱：去除 Cliloc 編號殘留，空值時依類型回退為可讀名稱
pub(crate) fn resolve_deco_display_name(kind: DecoKind, label: Option<&str>) -> String {
    let raw = label.map(str::trim).unwrap_or_default();
    let cleaned = strip_cliloc_suffix(raw);
    if !cleaned.is_empty() {
        return cleaned.to_string();
    }
    // 純 Cliloc 編號（如 `#1016093`）無自訂店名：維持原始值，交由客戶端既有路徑處理，不以 `Sign` 覆蓋
    if !raw.is_empty() {
        return raw.to_string();
    }
    match kind {
        DecoKind::Door => "Door",
        DecoKind::Sign => "Sign",
        DecoKind::PublicMoongate => "Moongate",
        DecoKind::Banker => "Banker",
        DecoKind::Static => "",
    }
    .to_string()
}

/// 去除 `#` 或 `//` 註解（引號內不視為註解）
fn strip_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    let mut in_quotes = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => in_quotes = !in_quotes,
            b'#' if !in_quotes => return &raw[..index],
            b'/' if !in_quotes && bytes.get(index + 1) == Some(&b'/') => return &raw[..index],
            _ => {}
        }
        index += 1;
    }
    raw
}

/// 解析 `(x, y, z)` 內容
fn parse_coords(raw: &str) -> Result<(i32, i32, i32), String> {
    let mut parts = raw.split(',');
    let x = parts
        .next()
        .ok_or_else(|| "座標缺少 X".to_string())?
        .trim()
        .parse::<i32>()
        .map_err(|_| format!("X 座標無效: {}", raw))?;
    let y = parts
        .next()
        .ok_or_else(|| "座標缺少 Y".to_string())?
        .trim()
        .parse::<i32>()
        .map_err(|_| format!("Y 座標無效: {}", raw))?;
    let z = parts
        .next()
        .ok_or_else(|| "座標缺少 Z".to_string())?
        .trim()
        .parse::<i32>()
        .map_err(|_| format!("Z 座標無效: {}", raw))?;
    if parts.next().is_some() {
        return Err(format!("座標欄位過多: {}", raw));
    }
    if !(-128..=127).contains(&z) {
        return Err(format!("Z 座標超出 i8 範圍: {}", z));
    }
    Ok((x, y, z))
}

/// 解析座標群組後的尾端（可選引號標籤與 `map=` 覆寫）
fn parse_trailing(trailing: &str) -> Result<(Option<String>, Option<u8>), String> {
    if trailing.is_empty() {
        return Ok((None, None));
    }

    let mut remainder = trailing;
    let mut label = None;
    if let Some(start) = trailing.find('"') {
        let after = &trailing[start + 1..];
        let end = after
            .find('"')
            .ok_or_else(|| "標籤字串缺少結尾引號".to_string())?;
        label = Some(after[..end].to_string());
        remainder = after[end + 1..].trim();
    }

    if remainder.is_empty() {
        return Ok((label, None));
    }

    let map_token = if remainder
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("map="))
    {
        remainder.get(4..).unwrap_or_default().trim()
    } else {
        return Err(format!("無法辨識的尾端欄位: {}", remainder));
    };

    let map_id = parse_u32(map_token).ok_or_else(|| format!("map 覆寫值無效: {}", map_token))?;
    let map_id = u8::try_from(map_id).map_err(|_| format!("map 覆寫值超出 u8 範圍: {}", map_id))?;

    Ok((label, Some(map_id)))
}

/// 解析十進位或 `0x` 十六進位整數
fn parse_u32(raw: &str) -> Option<u32> {
    let raw = raw.trim();
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        raw.parse::<u32>().ok()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deco_display_name_never_leaks_tag_or_cliloc_number() {
        use super::{DecoKind, resolve_deco_display_name};
        assert_eq!(resolve_deco_display_name(DecoKind::Door, None), "Door");
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("#1016093")), "#1016093");
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, None), "Sign");
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("  ")), "Sign");
        assert_eq!(
            resolve_deco_display_name(DecoKind::Sign, Some("B城銀行#1016093")),
            "B城銀行"
        );
        assert_eq!(
            resolve_deco_display_name(DecoKind::Sign, Some("B城銀行 ＃1016093 ")),
            "B城銀行"
        );
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("B城銀行")), "B城銀行");
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("Shop #1 Sign")), "Shop #1 Sign");
        assert_eq!(
            resolve_deco_display_name(DecoKind::Sign, Some("The Bakery #1016093")),
            "The Bakery"
        );
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("Bank #1")), "Bank");
        assert_eq!(resolve_deco_display_name(DecoKind::Sign, Some("Smith")), "Smith");
    }

    use super::*;
    use crate::core::asset_manager::{AssetManager, MemoryTerrain};
    use std::io::Write;
    use std::sync::Arc;

    fn memory_assets() -> Arc<AssetManager> {
        AssetManager::from_memory_terrain(MemoryTerrain::new().with_flat_map(0, 256, 256, 0))
    }

    fn deco_count(world: &mut World) -> usize {
        let mut query = world.query::<&WorldDecoKey>();
        query.iter(world).count()
    }

    #[test]
    fn parses_static_door_sign_moongate_banker_and_comments() {
        let content = r#"
# ServUO 範例
Map 0
Static 0x06A5 (1495, 1629, 0)   # 門扇
Door 0x06A5 (1496, 1629, 5)
Sign 0x0E3A (1490, 1629, 0) "Britain Bank"
PublicMoongate (1336, 1997, -5)
Banker (1497, 1629, 0)
Static 0x0A15 (1500, 1629, 0) map=1
"#;
        let outcome = parse_cfg_str(content, 0);
        assert!(outcome.issues.is_empty(), "issues: {:?}", outcome.issues);
        assert_eq!(outcome.entries.len(), 6);

        let first = &outcome.entries[0];
        assert_eq!(first.kind, DecoKind::Static);
        assert_eq!(first.item_id, 0x06A5);
        assert_eq!((first.x, first.y, first.z), (1495, 1629, 0));
        assert_eq!(first.map_id, 0);

        let sign = &outcome.entries[2];
        assert_eq!(sign.kind, DecoKind::Sign);
        assert_eq!(sign.label.as_deref(), Some("Britain Bank"));

        let gate = &outcome.entries[3];
        assert_eq!(gate.kind, DecoKind::PublicMoongate);
        assert_eq!(gate.item_id, PUBLIC_MOONGATE_ITEM_ID);

        let banker = &outcome.entries[4];
        assert_eq!(banker.kind, DecoKind::Banker);
        assert_eq!(banker.item_id, BANKER_BODY);

        let overridden = &outcome.entries[5];
        assert_eq!(overridden.map_id, 1);
    }

    #[test]
    fn britain_moongate_uses_servuo_ground_z() {
        // ServUO `PublicMoongate.PMList` 的 Britain 地面高度為 (1336, 1997, 5)；
        // 設成 0 會讓月門本體下陷、下半部被地面土塊遮住。
        let outcome = parse_cfg_str(include_str!("../../data/world/public_moongates.cfg"), 0);
        let britain = outcome
            .entries
            .iter()
            .find(|entry| {
                entry.kind == DecoKind::PublicMoongate
                    && entry.map_id == 0
                    && entry.x == 1336
                    && entry.y == 1997
            })
            .expect("應解析出 Britain 公共月門");
        assert_eq!(britain.z, 5, "Britain 月門 Z 應對齊 ServUO 的 5");
    }

    #[test]
    fn britain_spawn_plaza_has_no_blocking_bankers_or_doors() {
        let outcome = parse_cfg_str(include_str!("../../data/world/public_moongates.cfg"), 0);
        let blocking: Vec<&DecoEntry> = outcome
            .entries
            .iter()
            .filter(|entry| {
                entry.map_id == 0
                    && matches!(entry.kind, DecoKind::Banker | DecoKind::Door)
                    && (1490..=1502).contains(&entry.x)
                    && (1624..=1635).contains(&entry.y)
            })
            .collect();
        assert!(
            blocking.is_empty(),
            "Britain 出生點階梯前石板路不應生成裸身 Banker 或木門: {:?}",
            blocking
        );
    }

    #[test]
    fn non_moongate_deco_aligns_z_with_terrain_height() {
        use crate::core::asset_manager::MemoryTerrain;

        let mem = MemoryTerrain::new().with_flat_map(0, 4096, 4096, 20);
        let assets = AssetManager::from_memory_terrain(mem);

        let mut world = World::new();
        let cfg = "\
Map 0
Door 0x06A5 (1483, 1636, 0)
Banker (1484, 1636, 0)
";
        let report = import_decoration_str(&mut world, assets.as_ref(), cfg, 0);
        assert_eq!(report.spawned, 2);

        let mut door_query = world.query_filtered::<&Transform, With<DoorComponent>>();
        let door_tf = door_query.single(&world).expect("應生成 1 扇門");
        assert_eq!(door_tf.position.z, 20.0, "Door 應對齊地形高度而非沉入 z=0");

        let mut banker_query = world.query_filtered::<&Transform, With<Banker>>();
        let banker_tf = banker_query.single(&world).expect("應生成 1 名銀行員");
        assert_eq!(
            banker_tf.position.z, 20.0,
            "Banker 應對齊地形高度而非沉入 z=0"
        );
    }

    #[test]
    fn statics_and_elevated_signs_preserve_configured_z_without_ground_override() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        let mut mem = MemoryTerrain::new().with_flat_map(0, 4096, 4096, 0);
        // 模擬牆體格點（無可站立表面）
        mem = mem.with_tile(
            0,
            1251,
            1704,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0035,
                    z: 0,
                    height: 20,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(mem);
        let mut world = World::new();

        // 靜態裝飾應保留原精確 Z=4，即使格點為牆體或不同地面高度
        let statics_report = import_statics_str_to_index(
            &mut world,
            assets.as_ref(),
            "Map 0\nStatic 0x0B1A (1251, 1704, 4)\nStatic 0x0B1A (1540, 1716, 24)\n",
            0,
            Some(0),
        );
        assert_eq!(statics_report.spawned, 2);
        let index = world.resource::<WorldStaticsIndex>();
        let near_wall = index.query_aoi(0, 1251, 1704, 0);
        assert_eq!(near_wall.len(), 1);
        assert_eq!(near_wall[0].z, 4);
        let near_ground = index.query_aoi(0, 1540, 1716, 0);
        assert_eq!(near_ground.len(), 1);
        assert_eq!(near_ground[0].z, 24);

        // 掛在牆上的非零高度招牌也應保留 Z=26
        let sign_report = import_decoration_str(
            &mut world,
            assets.as_ref(),
            "Map 0\nSign 0x129C (1251, 1704, 26) \"Shop Sign\"\n",
            0,
        );
        assert_eq!(sign_report.spawned, 1);
        let mut sign_query = world.query_filtered::<&Transform, With<SignComponent>>();
        let sign_tf = sign_query.single(&world).expect("應生成 1 面招牌");
        assert_eq!(sign_tf.position.z, 26.0);
    }

    #[test]
    fn invalid_lines_are_reported_not_panicking() {
        let content = r#"
Static 0x06A5 (1495, 1629)
Static 0x06A5 (1495, 1629, 999)
Garbage 0x1 (1, 2, 3)
Door (1, 2, 3)
Map abc
Static 0x06A5 (1, 2, 3) trailing
"#;
        let outcome = parse_cfg_str(content, 0);
        assert!(outcome.entries.is_empty());
        assert_eq!(outcome.issues.len(), 6);
    }

    #[test]
    fn import_is_idempotent_across_repeated_calls() {
        let assets = memory_assets();
        let dir = tempfile::tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("deco.cfg");
        let mut file = std::fs::File::create(&path).expect("建立 cfg 失敗");
        writeln!(
            file,
            "Map 0\nStatic 0x06A5 (1495, 1629, 0)\nDoor 0x06A5 (1496, 1629, 5)\n\
             Sign 0x0E3A (1490, 1629, 0) \"Britain Bank\"\nPublicMoongate (1336, 1997, -5)\n\
             Banker (1497, 1629, 0)"
        )
        .expect("寫入 cfg 失敗");
        drop(file);

        let mut world = World::new();
        let first = import_decoration_cfg(&mut world, assets.as_ref(), &path).expect("首次匯入");
        assert_eq!(first.total, 5);
        assert_eq!(first.spawned, 5);
        assert_eq!(first.duplicates, 0);
        assert_eq!(first.invalid_lines, 0);
        assert_eq!(deco_count(&mut world), 5);

        let second = import_decoration_cfg(&mut world, assets.as_ref(), &path).expect("二次匯入");
        assert_eq!(second.spawned, 0);
        assert_eq!(second.duplicates, 5);
        assert_eq!(deco_count(&mut world), 5);
    }

    #[test]
    fn rejects_entries_on_unloaded_map() {
        let assets = memory_assets();
        let mut world = World::new();
        let report = import_decoration_str(
            &mut world,
            assets.as_ref(),
            "Map 9\nStatic 0x1 (10, 20, 0)\n",
            0,
        );
        assert_eq!(report.total, 1);
        assert_eq!(report.spawned, 0);
        assert_eq!(report.rejected_maps, 1);
        assert_eq!(deco_count(&mut world), 0);
    }

    #[test]
    fn banker_spawns_mobile_not_item() {
        let assets = memory_assets();
        let mut world = World::new();
        let report = import_decoration_str(&mut world, assets.as_ref(), "Banker (10, 20, 0)\n", 0);
        assert_eq!(report.spawned, 1);

        let mut banker_query = world.query_filtered::<(
            &Transform,
            &crate::core::item_network::PlayerEquipment,
        ), With<Mobile>>();
        assert_eq!(banker_query.iter(&world).count(), 1);
        let mut ground_item_query = world.query_filtered::<&Item, With<Transform>>();
        assert_eq!(ground_item_query.iter(&world).count(), 0);
    }

    #[test]
    fn public_moongate_z_aligns_with_terrain_height() {
        use crate::core::asset_manager::MemoryTerrain;

        let mem = MemoryTerrain::new().with_flat_map(1, 4096, 4096, 25);
        let assets = AssetManager::from_memory_terrain(mem);
        let mut world = World::new();
        let report = import_decoration_str(
            &mut world,
            assets.as_ref(),
            "Map 1\nPublicMoongate (3450, 2677, 0)\n",
            0,
        );
        assert_eq!(report.spawned, 1);

        let mut gate_query = world.query_filtered::<&Transform, With<MoongateComponent>>();
        let transform = gate_query.single(&world).expect("應生成 1 座公共月門");
        assert_eq!(transform.map_id, 1);
        assert_eq!(transform.position.z, 25.0, "月門應對齊地形高度而非沉入 z=0");
    }

    #[test]
    fn public_moongates_cfg_covers_all_catalog_public_moongates() {
        use crate::core::ecs::systems::moongate_catalog::PUBLIC_MOONGATES_SCRIPT_PATH;

        let catalog = MoongateCatalog::load_from_file(Path::new(PUBLIC_MOONGATES_SCRIPT_PATH))
            .expect("應成功載入公共月門 Rhai 目錄");
        let outcome = parse_cfg_str(include_str!("../../data/world/public_moongates.cfg"), 0);
        assert!(
            outcome.issues.is_empty(),
            "public_moongates.cfg 不應有無效行: {:?}",
            outcome.issues
        );

        let cfg_gates: HashSet<(u8, i32, i32)> = outcome
            .entries
            .iter()
            .filter(|entry| entry.kind == DecoKind::PublicMoongate)
            .map(|entry| (entry.map_id, entry.x, entry.y))
            .collect();

        let mut missing = Vec::new();
        for facet in catalog.facets() {
            for dest in &facet.gates {
                let coord = (dest.map_id, i32::from(dest.x), i32::from(dest.y));
                if !cfg_gates.contains(&coord) {
                    missing.push(format!(
                        "Map {} {} ({}, {}, {})",
                        dest.map_id, dest.name, dest.x, dest.y, dest.z
                    ));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "public_moongates.cfg 缺少對應返回公共月門：{:?}",
            missing
        );
    }

    #[test]
    fn sync_public_moongates_from_catalog_fills_missing_and_is_idempotent() {
        use crate::core::asset_manager::MemoryTerrain;
        use crate::core::ecs::systems::moongate_catalog::PUBLIC_MOONGATES_SCRIPT_PATH;

        let catalog = MoongateCatalog::load_from_file(Path::new(PUBLIC_MOONGATES_SCRIPT_PATH))
            .expect("應成功載入公共月門 Rhai 目錄");
        let mem = MemoryTerrain::new()
            .with_flat_map(0, 7168, 4096, 5)
            .with_flat_map(1, 7168, 4096, 5)
            .with_flat_map(2, 2304, 1600, -10)
            .with_flat_map(3, 2560, 2048, -65)
            .with_flat_map(4, 1448, 1448, 25)
            .with_flat_map(5, 1280, 4096, -38);
        let assets = AssetManager::from_memory_terrain(mem);
        let mut world = World::new();

        // 先僅匯入 1 座 Felucca Britain 月門，模擬其餘點位缺漏
        let report = import_decoration_str(
            &mut world,
            assets.as_ref(),
            "Map 0\nPublicMoongate (1336, 1997, 5)\n",
            0,
        );
        assert_eq!(report.spawned, 1);

        let expected_total: usize = catalog.facets().iter().map(|f| f.gates.len()).sum();
        let added = sync_public_moongates_from_catalog(&mut world, assets.as_ref(), &catalog);
        assert_eq!(added, expected_total - 1, "應僅補齊缺漏的公共月門");

        let added_again = sync_public_moongates_from_catalog(&mut world, assets.as_ref(), &catalog);
        assert_eq!(added_again, 0, "重複同步不應產生重複月門");

        let mut gate_query = world.query::<(
            &Transform,
            &MoongateComponent,
            &ItemLocation,
            &NetworkSerial,
        )>();
        let gates: Vec<_> = gate_query.iter(&world).collect();
        assert_eq!(gates.len(), expected_total);
        for (_, gate, loc, serial) in gates {
            assert!(gate.is_public);
            assert_eq!(*loc, ItemLocation::Ground);
            assert_ne!(serial.serial, 0);
        }
    }

    #[test]
    fn world_deco_template_contains_only_public_moongates() {
        let outcome = parse_cfg_str(include_str!("../../data/world/public_moongates.cfg"), 0);
        assert!(
            outcome.issues.is_empty(),
            "世界裝飾樣板不應有語法問題: {:?}",
            outcome.issues
        );
        assert!(
            !outcome.entries.is_empty(),
            "世界裝飾樣板應保留公共月門條目"
        );
        let non_moongates: Vec<&DecoEntry> = outcome
            .entries
            .iter()
            .filter(|entry| entry.kind != DecoKind::PublicMoongate)
            .collect();
        assert!(
            non_moongates.is_empty(),
            "世界裝飾樣板僅應保留 PublicMoongate，不應混雜其他物件: {:?}",
            non_moongates
        );
    }

    #[test]
    fn policy_rejects_disallowed_kinds_and_wrong_map() {
        let assets = memory_assets();
        let mut world = World::new();
        let cfg = "\
Map 0
PublicMoongate (1336, 1997, 5)
Door 0x06A5 (1483, 1636, 0)
Sign 0x0E3A (1481, 1634, 0) \"Britain Smithy\"
Banker (3496, 2568, 0)
";
        let report = import_decoration_str_with_policy(
            &mut world,
            assets.as_ref(),
            cfg,
            0,
            DecoImportPolicy::public_moongates_only(),
        );
        assert_eq!(report.spawned, 1);
        assert_eq!(report.rejected_kinds, 3);
        assert_eq!(report.rejected_maps, 0);
    }

    #[test]
    fn real_world_assets_all_public_moongates_have_valid_terrain_and_aligned_z() {
        use crate::core::ecs::systems::moongate_catalog::PUBLIC_MOONGATES_SCRIPT_PATH;

        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }

        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實 world-map.rpx 與 physics-traits.rpx");
        let catalog = MoongateCatalog::load_from_file(Path::new(PUBLIC_MOONGATES_SCRIPT_PATH))
            .expect("應成功載入公共月門 Rhai 目錄");

        let mut world = World::new();
        let report = import_decoration_cfg(
            &mut world,
            assets.as_ref(),
            Path::new("data/world/public_moongates.cfg"),
        )
        .expect("應成功匯入 public_moongates.cfg");
        assert_eq!(report.rejected_maps, 0, "六大面皆應成功載入地形");

        let extra_synced =
            sync_public_moongates_from_catalog(&mut world, assets.as_ref(), &catalog);
        assert_eq!(
            extra_synced, 0,
            "public_moongates.cfg 已補齊全部目錄月門，同步不應再缺漏"
        );

        let mut gate_query = world.query::<(
            &Transform,
            &MoongateComponent,
            &ItemLocation,
            &NetworkSerial,
        )>();
        let spawned_gates: Vec<(u8, i32, i32, i32)> = gate_query
            .iter(&world)
            .filter(|(_, gate, loc, serial)| {
                gate.is_public && **loc == ItemLocation::Ground && serial.serial != 0
            })
            .map(|(t, _, _, _)| {
                (
                    t.map_id,
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    t.position.z.round() as i32,
                )
            })
            .collect();

        for facet in catalog.facets() {
            assert!(
                assets.has_terrain_map(facet.map_id),
                "缺少大陸地圖 map_id={}",
                facet.map_id
            );
            for dest in &facet.gates {
                let expected_z =
                    i32::from(assets.resolve_spawn_z(dest.map_id, dest.x, dest.y, dest.z));
                let found = spawned_gates.iter().find(|&&(m, x, y, _)| {
                    m == dest.map_id && x == i32::from(dest.x) && y == i32::from(dest.y)
                });
                let Some(&(_, _, _, actual_z)) = found else {
                    panic!(
                        "缺少返回公共月門實體: Map {} {} ({}, {}, {})",
                        dest.map_id, dest.name, dest.x, dest.y, dest.z
                    );
                };
                assert_eq!(
                    actual_z, expected_z,
                    "Map {} {} ({}, {}) 月門高度 {} 應與地形解析高度 {} 一致",
                    dest.map_id, dest.name, dest.x, dest.y, actual_z, expected_z
                );
            }
        }
    }
}
