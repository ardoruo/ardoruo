//! 全圖建築門扇自動生成器（對齊 ServUO `DoorGenerator` 邏輯）
//!
//! UO 靜態地圖資料（`world-map.rpx`）僅包含建築牆體、門框與地板，不包含可互動門扇。
//! 本模組掃描各已載入地圖的高牆靜態物件（`WALL` 且 `height >= 15`），自動辨識單格／雙格
//! 門框開口並於真實可站立高度生成 [`DoorComponent`] 實體（掛載 [`ItemLocation::Ground`]
//! 與 [`NetworkSerial`]），同時支援依 UO 標準門組推算開啟圖形與位移偏移量。
//!
//! 本模組不觸碰 `rpx.rs` 與 `link_table.rs`。

use std::collections::{HashMap, HashSet};

use bevy_ecs::prelude::*;
use glam::Vec3;
use tracing::info;

use crate::core::asset_manager::{AssetManager, StaticWallTile, tile_flags};
use crate::core::ecs::components::{Item, NetworkSync, Tag, Transform};
use crate::core::ecs::systems::world_objects::{DoorBlockers, DoorComponent};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::ItemLocation;
use crate::core::world_facet_loader::{FacetRegionEntry, WorldRegionsCatalog};

/// Felucca／Trammel 經典地下城與下水道座標空間起點 X（`x >= 5120 && y < 2304`）
const CLASSIC_DUNGEON_MIN_X: i32 = 5120;
/// Felucca／Trammel 經典地下城與下水道座標空間上限 Y（其下方為 Lost Lands 地表）
const CLASSIC_DUNGEON_MAX_Y: i32 = 2304;
/// Lord British's Castle 主體範圍（官方門扇已由 `doors.cfg` 完整收錄，不另行自動補門）
const LORD_BRITISH_CASTLE_X_RANGE: std::ops::RangeInclusive<i32> = 1300..=1395;
const LORD_BRITISH_CASTLE_Y_RANGE: std::ops::RangeInclusive<i32> = 1570..=1680;
/// Blackthorn Castle 主體範圍（同時涵蓋 Felucca 與 Trammel，避免 Felucca 缺少區域標籤時誤生門）
const BLACKTHORN_CASTLE_X_RANGE: std::ops::RangeInclusive<i32> = 1466..=1582;
const BLACKTHORN_CASTLE_Y_RANGE: std::ops::RangeInclusive<i32> = 1377..=1505;

/// 標準建築高牆最小高度（過濾高度 5~10 的戶外矮柵欄／欄杆）
const MIN_BUILDING_WALL_HEIGHT: u8 = 15;
/// 預設城鎮建築門組基底（Dark Wood Door: `0x06A5`..=`0x06B4`）
pub const DEFAULT_WORLD_DOOR_BASE_ID: u16 = 0x06A5;

/// UO 標準門／柵欄門組基底 ID 清單（每組 16 個連續 ItemID，對應 8 朝向 × 開/關）
const STANDARD_DOOR_BASES: [u16; 19] = [
    0x00E8, // Secret Stone Door 1
    0x0314, // Secret Dungeon Door
    0x0324, // Secret Stone Door 2
    0x0334, // Secret Wooden Door
    0x0344, // Secret Stone Door 3
    0x0354, // Secret Light Wood Door
    0x0675, // Metal Door
    0x0685, // Barred Metal Door
    0x0695, // Rattan Door
    0x06A5, // Dark Wood Door
    0x06B5, // Medium Wood Door
    0x06C5, // Metal Door 2
    0x06D5, // Light Wood Door
    0x06E5, // Strong Wood Door
    0x0824, // Iron Gate
    0x0839, // Light Wood Gate
    0x084C, // Iron Gate Short
    0x0866, // Dark Wood Gate
    0x1FED, // Barred Metal Door 2
];

/// SE／Tokuno 滑門基底 ID 清單（每組 8 個連續 ItemID，對應 4 滑動方向 × 開/關）
const SLIDING_DOOR_BASES: [u16; 3] = [
    0x2A05, // Shoji / Sliding Door Set 1 (0x2A05..=0x2A0C)
    0x2A0D, // Shoji / Sliding Door Set 2 (0x2A0D..=0x2A14)
    0x2A15, // Shoji / Sliding Door Set 3 (0x2A15..=0x2A1C)
];

/// UO 標準門扇朝向（對齊 ServUO `DoorFacing`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorFacing {
    WestCW = 0,
    EastCCW = 2,
    WestCCW = 4,
    EastCW = 6,
    SouthCW = 8,
    NorthCCW = 10,
    SouthCCW = 12,
    NorthCW = 14,
}

impl DoorFacing {
    /// 取得門組開啟時的標準座標偏移 `(dx, dy)`（嚴格對齊 ServUO `BaseDoor.m_Offsets`）
    #[must_use]
    pub const fn open_offset(self) -> (i32, i32) {
        match self {
            Self::WestCW => (-1, 1),
            Self::EastCCW => (1, 1),
            Self::WestCCW => (-1, 0),
            Self::EastCW => (1, -1),
            Self::SouthCW => (1, 1),
            Self::NorthCCW => (1, -1),
            Self::SouthCCW => (0, 0),
            Self::NorthCW => (0, -1),
        }
    }

    /// 計算指定門組基底下的 `(closed_id, open_id, dx, dy)`
    #[must_use]
    pub const fn spec_for_base(self, base_id: u16) -> (u16, u16, i32, i32) {
        let closed_id = base_id.saturating_add(self as u16);
        let open_id = closed_id.saturating_add(1);
        let (dx, dy) = self.open_offset();
        (closed_id, open_id, dx, dy)
    }

    /// 判斷此朝向是否為東西向門（通行方向為南北 `y ± 1`）
    #[must_use]
    const fn is_east_west(self) -> bool {
        matches!(
            self,
            Self::WestCW | Self::EastCCW | Self::WestCCW | Self::EastCW
        )
    }
}

/// 依關閉門扇 `closed_id` 推算標準 UO 開啟圖形與位移 `(open_id, open_offset_dx, open_offset_dy)`
#[must_use]
pub fn infer_door_open_spec(closed_id: u16) -> (u16, i32, i32) {
    for base in STANDARD_DOOR_BASES {
        let end = base.saturating_add(15);
        if (base..=end).contains(&closed_id) {
            let offset = closed_id - base;
            let even_offset = offset & !1;
            let open_id = base.saturating_add(even_offset).saturating_add(1);
            let (dx, dy) = match even_offset {
                0 => DoorFacing::WestCW.open_offset(),
                2 => DoorFacing::EastCCW.open_offset(),
                4 => DoorFacing::WestCCW.open_offset(),
                6 => DoorFacing::EastCW.open_offset(),
                8 => DoorFacing::SouthCW.open_offset(),
                10 => DoorFacing::NorthCCW.open_offset(),
                12 => DoorFacing::SouthCCW.open_offset(),
                14 => DoorFacing::NorthCW.open_offset(),
                _ => (0, 0),
            };
            return (open_id, dx, dy);
        }
    }
    for base in SLIDING_DOOR_BASES {
        let end = base.saturating_add(7);
        if (base..=end).contains(&closed_id) {
            let offset = closed_id - base;
            let even_offset = offset & !1;
            let open_id = base.saturating_add(even_offset).saturating_add(1);
            let (dx, dy) = match even_offset {
                0 => (-1, 0),
                2 => (1, 0),
                4 => (0, 1),
                6 => (0, -1),
                _ => (0, 0),
            };
            return (open_id, dx, dy);
        }
    }
    (closed_id.saturating_add(1), 0, 0)
}

/// 依門扇目前的關閉圖形推算「下一朝向」的門組規格 `(closed_id, open_id, dx, dy)`。
///
/// 供 GM `[flip` 旋轉門扇朝向（每組 8 朝向 × 開/關，往下一偶數偏移）；非標準門組回傳 `None`。
#[must_use]
pub fn flip_door_spec(closed_id: u16) -> Option<(u16, u16, i32, i32)> {
    for base in STANDARD_DOOR_BASES {
        if (base..=base.saturating_add(15)).contains(&closed_id) {
            let next_offset = ((closed_id - base) & !1).wrapping_add(2) % 16;
            let next_closed = base.saturating_add(next_offset);
            let (dx, dy) = match next_offset {
                0 => DoorFacing::WestCW.open_offset(),
                2 => DoorFacing::EastCCW.open_offset(),
                4 => DoorFacing::WestCCW.open_offset(),
                6 => DoorFacing::EastCW.open_offset(),
                8 => DoorFacing::SouthCW.open_offset(),
                10 => DoorFacing::NorthCCW.open_offset(),
                12 => DoorFacing::SouthCCW.open_offset(),
                14 => DoorFacing::NorthCW.open_offset(),
                _ => (0, 0),
            };
            return Some((next_closed, next_closed.saturating_add(1), dx, dy));
        }
    }
    for base in SLIDING_DOOR_BASES {
        if (base..=base.saturating_add(7)).contains(&closed_id) {
            let next_offset = ((closed_id - base) & !1).wrapping_add(2) % 8;
            let next_closed = base.saturating_add(next_offset);
            let (dx, dy) = match next_offset {
                0 => (-1, 0),
                2 => (1, 0),
                4 => (0, 1),
                6 => (0, -1),
                _ => (0, 0),
            };
            return Some((next_closed, next_closed.saturating_add(1), dx, dy));
        }
    }
    None
}

/// 單扇待生成世界門扇規格
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedDoorSpec {
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    pub facing: DoorFacing,
    pub closed_id: u16,
    pub open_id: u16,
    pub open_offset_dx: i32,
    pub open_offset_dy: i32,
}

/// 全圖門扇自動生成報告
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DoorGenReport {
    pub scanned_maps: usize,
    pub generated: usize,
    pub skipped_existing: usize,
}

/// 掃描所有已載入地圖並自動生成建築門扇（冪等：已有門扇之座標不會重複生成）
pub fn generate_world_doors(world: &mut World, assets: &AssetManager) -> DoorGenReport {
    let mut report = DoorGenReport::default();

    world.register_component::<DoorComponent>();
    world.register_component::<Item>();
    world.register_component::<Transform>();
    world.register_component::<ItemLocation>();
    world.register_component::<Tag>();
    world.register_component::<NetworkSync>();
    world.register_component::<NetworkSerial>();

    let mut existing_coords: HashSet<(u8, i32, i32, i8)> = {
        let mut query = world.query_filtered::<&Transform, With<DoorComponent>>();
        query
            .iter(world)
            .map(|t| {
                (
                    t.map_id,
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    t.position
                        .z
                        .round()
                        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
                )
            })
            .collect()
    };
    let existing_by_xy: HashMap<(u8, i32, i32), Vec<i8>> = {
        let mut map: HashMap<(u8, i32, i32), Vec<i8>> = HashMap::new();
        for &(m, x, y, z) in &existing_coords {
            map.entry((m, x, y)).or_default().push(z);
        }
        map
    };

    let regions = world.get_resource::<WorldRegionsCatalog>().cloned();
    let map_ids = assets.loaded_terrain_map_ids();
    for map_id in map_ids {
        report.scanned_maps += 1;
        let specs = scan_map_door_placements_with_regions(assets, map_id, regions.as_ref());
        for spec in specs {
            if has_existing_door_nearby(&existing_by_xy, &spec) {
                report.skipped_existing += 1;
                continue;
            }
            if !existing_coords.insert((spec.map_id, spec.x, spec.y, spec.z)) {
                report.skipped_existing += 1;
                continue;
            }
            spawn_generated_door(world, &spec);
            report.generated += 1;
        }
    }

    if report.generated > 0 {
        info!(
            "🚪 全圖門扇自動生成完成：掃描 {} 張地圖，新增 {} 扇門（略過 {} 扇既有門）",
            report.scanned_maps, report.generated, report.skipped_existing
        );
    }

    report
}

/// 掃描單張地圖之靜態高牆開口並推算門扇清單（自動排除地下城與下水道區域）
#[must_use]
pub fn scan_map_door_placements(assets: &AssetManager, map_id: u8) -> Vec<GeneratedDoorSpec> {
    scan_map_door_placements_with_regions(assets, map_id, None)
}

fn is_solid_door_frame_tile(assets: &AssetManager, map_id: u8, x: i32, y: i32, wz: i32) -> bool {
    let Some(col) = assets.query_tile(map_id, x, y) else {
        return false;
    };
    col.statics.iter().any(|s| {
        !is_castle_block_wall(s.item_id)
            && (s.flags & tile_flags::WALL) != 0
            && (s.flags & tile_flags::IMPASSABLE) != 0
            && s.height >= MIN_BUILDING_WALL_HEIGHT
            && (i32::from(s.z) - wz).abs() <= 4
    })
}

/// 掃描單張地圖之靜態高牆開口並推算門扇清單（結合 `WorldRegionsCatalog` 排除地下城、洞穴與下水道）
#[must_use]
pub fn scan_map_door_placements_with_regions(
    assets: &AssetManager,
    map_id: u8,
    regions: Option<&WorldRegionsCatalog>,
) -> Vec<GeneratedDoorSpec> {
    let walls = assets.collect_map_wall_tiles(map_id, MIN_BUILDING_WALL_HEIGHT);
    if walls.is_empty() {
        return Vec::new();
    }

    let mut wall_map: HashMap<(i32, i32), Vec<StaticWallTile>> = HashMap::new();
    for wall in &walls {
        wall_map
            .entry((i32::from(wall.x), i32::from(wall.y)))
            .or_default()
            .push(*wall);
    }

    let mut occupied: HashSet<(i32, i32, i8)> = HashSet::new();
    let mut results = Vec::new();

    for wall in &walls {
        if is_castle_block_wall(wall.item_id) {
            continue;
        }
        let wx = i32::from(wall.x);
        let wy = i32::from(wall.y);
        let wz = i32::from(wall.z);
        if !is_solid_door_frame_tile(assets, map_id, wx, wy, wz) {
            continue;
        }

        // 1) 檢查東西向牆壁（門在 wx + 1, wy，通行方向為南北 y ± 1）
        // 必須同時滿足：
        // - 門洞本身無牆，且前後（北 wy - 1、南 wy + 1）皆無牆壁或 IMPASSABLE 阻擋；
        // - 兩側門框至少一側沿東西向延伸，且不可為兩條平行南北牆（排除空心厚石牆與走廊）。
        let ex = wx + 1;
        if !is_excluded_door_location(map_id, ex, wy, regions)
            && !has_wall_near(&wall_map, ex, wy, wz)
            && !is_passage_blocked(assets, map_id, ex, wy - 1, wz)
            && !is_passage_blocked(assets, map_id, ex, wy + 1, wz)
        {
            let w_ew = has_wall_near(&wall_map, wx - 1, wy, wz);
            let w_ns_both = has_wall_near(&wall_map, wx, wy - 1, wz)
                && has_wall_near(&wall_map, wx, wy + 1, wz);

            if has_non_castle_wall_near(&wall_map, ex + 1, wy, wz) {
                let rx = ex + 1;
                let e_ew = has_wall_near(&wall_map, rx + 1, wy, wz);
                let e_ns_both = has_wall_near(&wall_map, rx, wy - 1, wz)
                    && has_wall_near(&wall_map, rx, wy + 1, wz);
                let valid_frame = (w_ew || e_ew) && !(w_ns_both && !w_ew) && !(e_ns_both && !e_ew);
                if valid_frame
                    && let Some(door_z) = resolve_door_opening_z(assets, map_id, ex, wy, wz)
                    && occupied.insert((ex, wy, door_z))
                {
                    results.push(build_door_spec(map_id, ex, wy, door_z, DoorFacing::WestCW));
                }
            } else if !is_excluded_door_location(map_id, ex + 1, wy, regions)
                && !has_wall_near(&wall_map, ex + 1, wy, wz)
                && has_non_castle_wall_near(&wall_map, ex + 2, wy, wz)
                && !is_passage_blocked(assets, map_id, ex + 1, wy - 1, wz)
                && !is_passage_blocked(assets, map_id, ex + 1, wy + 1, wz)
            {
                let rx = ex + 2;
                let e_ew = has_wall_near(&wall_map, rx + 1, wy, wz);
                let e_ns_both = has_wall_near(&wall_map, rx, wy - 1, wz)
                    && has_wall_near(&wall_map, rx, wy + 1, wz);
                let valid_frame = (w_ew || e_ew) && !(w_ns_both && !w_ew) && !(e_ns_both && !e_ew);
                if valid_frame
                    && let (Some(z1), Some(z2)) = (
                        resolve_door_opening_z(assets, map_id, ex, wy, wz),
                        resolve_door_opening_z(assets, map_id, ex + 1, wy, wz),
                    )
                    && (i32::from(z1) - i32::from(z2)).abs() <= 2
                {
                    if occupied.insert((ex, wy, z1)) {
                        results.push(build_door_spec(map_id, ex, wy, z1, DoorFacing::WestCW));
                    }
                    if occupied.insert((ex + 1, wy, z2)) {
                        results.push(build_door_spec(map_id, ex + 1, wy, z2, DoorFacing::EastCCW));
                    }
                }
            }
        }

        // 2) 檢查南北向牆壁（門在 wx, wy + 1，通行方向為東西 x ± 1）
        let ny = wy + 1;
        if !is_excluded_door_location(map_id, wx, ny, regions)
            && !has_wall_near(&wall_map, wx, ny, wz)
            && !is_passage_blocked(assets, map_id, wx - 1, ny, wz)
            && !is_passage_blocked(assets, map_id, wx + 1, ny, wz)
        {
            let n_ns = has_wall_near(&wall_map, wx, wy - 1, wz);
            let n_ew_both = has_wall_near(&wall_map, wx - 1, wy, wz)
                && has_wall_near(&wall_map, wx + 1, wy, wz);

            if has_non_castle_wall_near(&wall_map, wx, ny + 1, wz) {
                let sy = ny + 1;
                let s_ns = has_wall_near(&wall_map, wx, sy + 1, wz);
                let s_ew_both = has_wall_near(&wall_map, wx - 1, sy, wz)
                    && has_wall_near(&wall_map, wx + 1, sy, wz);
                let valid_frame = (n_ns || s_ns) && !(n_ew_both && !n_ns) && !(s_ew_both && !s_ns);
                if valid_frame
                    && let Some(door_z) = resolve_door_opening_z(assets, map_id, wx, ny, wz)
                    && occupied.insert((wx, ny, door_z))
                {
                    results.push(build_door_spec(map_id, wx, ny, door_z, DoorFacing::NorthCW));
                }
            } else if !is_excluded_door_location(map_id, wx, ny + 1, regions)
                && !has_wall_near(&wall_map, wx, ny + 1, wz)
                && has_non_castle_wall_near(&wall_map, wx, ny + 2, wz)
                && !is_passage_blocked(assets, map_id, wx - 1, ny + 1, wz)
                && !is_passage_blocked(assets, map_id, wx + 1, ny + 1, wz)
            {
                let sy = ny + 2;
                let s_ns = has_wall_near(&wall_map, wx, sy + 1, wz);
                let s_ew_both = has_wall_near(&wall_map, wx - 1, sy, wz)
                    && has_wall_near(&wall_map, wx + 1, sy, wz);
                let valid_frame = (n_ns || s_ns) && !(n_ew_both && !n_ns) && !(s_ew_both && !s_ns);
                if valid_frame
                    && let (Some(z1), Some(z2)) = (
                        resolve_door_opening_z(assets, map_id, wx, ny, wz),
                        resolve_door_opening_z(assets, map_id, wx, ny + 1, wz),
                    )
                    && (i32::from(z1) - i32::from(z2)).abs() <= 2
                {
                    if occupied.insert((wx, ny, z1)) {
                        results.push(build_door_spec(map_id, wx, ny, z1, DoorFacing::NorthCW));
                    }
                    if occupied.insert((wx, ny + 1, z2)) {
                        results.push(build_door_spec(
                            map_id,
                            wx,
                            ny + 1,
                            z2,
                            DoorFacing::SouthCCW,
                        ));
                    }
                }
            }
        }
    }

    // 反走廊／反厚城牆通道後過濾：
    // UO 門扇僅為單格或雙格寬，若同向候選門沿通行方向緊鄰另一排同向門
    // （例如城牆頂部走道、雙層厚石牆夾縫），則為走廊而非建築門洞，一律剔除。
    let ew_coords: HashSet<(i32, i32, i8)> = results
        .iter()
        .filter(|s| s.facing.is_east_west())
        .map(|s| (s.x, s.y, s.z))
        .collect();
    let ns_coords: HashSet<(i32, i32, i8)> = results
        .iter()
        .filter(|s| !s.facing.is_east_west())
        .map(|s| (s.x, s.y, s.z))
        .collect();

    results.retain(|s| {
        if s.facing.is_east_west() {
            !ew_coords.contains(&(s.x, s.y - 1, s.z)) && !ew_coords.contains(&(s.x, s.y + 1, s.z))
        } else {
            !ns_coords.contains(&(s.x - 1, s.y, s.z)) && !ns_coords.contains(&(s.x + 1, s.y, s.z))
        }
    });

    results
}

/// 判斷該座標是否位於不應自動生成城鎮木門的地下城、下水道、洞穴或禁區
fn is_excluded_door_location(
    map_id: u8,
    x: i32,
    y: i32,
    regions: Option<&WorldRegionsCatalog>,
) -> bool {
    let matching_region =
        regions.and_then(|catalog| find_highest_priority_region(catalog, map_id, x, y));

    if let Some(region) = matching_region
        && is_non_town_dungeon_region(region)
    {
        return true;
    }

    // Felucca (0) / Trammel (1) 的 Lord British's Castle 與 Blackthorn Castle 主體門扇
    // 已於 `doors.cfg` 完整收錄，排除自動掃描避免在城堡開放拱門、庭院門洞與城牆走道多餘生成木門。
    if matches!(map_id, 0 | 1)
        && ((LORD_BRITISH_CASTLE_X_RANGE.contains(&x) && LORD_BRITISH_CASTLE_Y_RANGE.contains(&y))
            || (BLACKTHORN_CASTLE_X_RANGE.contains(&x) && BLACKTHORN_CASTLE_Y_RANGE.contains(&y)))
    {
        return true;
    }

    // Felucca (0) / Trammel (1) 的 x >= 5120 && y < 2304 為經典地下城與下水道區塊
    // （包含 Britain Sewers、Despise、Deceit、Shame、Wrong、Covetous、Destard、Hythloth 等），
    // 除非明確標示為 TownRegion（例如精靈城 Heartwood），否則一律禁止自動生成城鎮木門。
    if matches!(map_id, 0 | 1) && x >= CLASSIC_DUNGEON_MIN_X && y < CLASSIC_DUNGEON_MAX_Y {
        let is_explicit_town =
            matching_region.is_some_and(|r| r.region_type.eq_ignore_ascii_case("TownRegion"));
        if !is_explicit_town {
            return true;
        }
    }

    false
}

fn find_highest_priority_region(
    catalog: &WorldRegionsCatalog,
    map_id: u8,
    x: i32,
    y: i32,
) -> Option<&FacetRegionEntry> {
    let entries = catalog.by_map.get(&map_id)?;
    entries
        .iter()
        .filter(|entry| {
            entry.rects.iter().any(|r| {
                x >= r.x
                    && x < r.x.saturating_add(r.width)
                    && y >= r.y
                    && y < r.y.saturating_add(r.height)
            })
        })
        .max_by_key(|entry| entry.priority)
}

fn is_non_town_dungeon_region(entry: &FacetRegionEntry) -> bool {
    let ty = entry.region_type.as_str();
    if matches!(
        ty,
        "DungeonRegion"
            | "BlackthornDungeon"
            | "BlackthornCastle"
            | "DoomGuardianRegion"
            | "TombOfKingsRegion"
            | "MondainRegion"
            | "Underwater"
            | "ExploringDeepCreaturesRegion"
            | "Jail"
            | "GreenAcres"
            | "TwistedWealdDesert"
    ) {
        return true;
    }

    let name_lower = entry.name.to_ascii_lowercase();
    const EXCLUDED_NAME_KEYWORDS: [&str; 12] = [
        "dungeon",
        "sewer",
        "cave",
        "mine",
        "crypt",
        "tomb",
        "lair",
        "hive",
        "abyss",
        "underworld",
        "jail",
        "prison",
    ];
    EXCLUDED_NAME_KEYWORDS
        .iter()
        .any(|kw| name_lower.contains(kw))
}

/// 判斷是否為城堡／城牆／要塞石材牆體（含黑石城堡 `0x0057..=0x009F`、城堡大理石拱門 `0x00C7..=0x00DF`、
/// 砂岩城牆與垛口 `0x0158..=0x017F`）。這類城堡與城牆的合法門扇由 `doors.cfg` 明確定義，不自動塞木門。
fn is_castle_block_wall(item_id: u16) -> bool {
    matches!(item_id, 0x0057..=0x009F | 0x00C7..=0x00DF | 0x0158..=0x017F)
}

fn has_wall_near(
    wall_map: &HashMap<(i32, i32), Vec<StaticWallTile>>,
    x: i32,
    y: i32,
    wz: i32,
) -> bool {
    let Some(list) = wall_map.get(&(x, y)) else {
        return false;
    };
    list.iter().any(|w| (i32::from(w.z) - wz).abs() <= 4)
}

fn has_non_castle_wall_near(
    wall_map: &HashMap<(i32, i32), Vec<StaticWallTile>>,
    x: i32,
    y: i32,
    wz: i32,
) -> bool {
    let Some(list) = wall_map.get(&(x, y)) else {
        return false;
    };
    list.iter()
        .any(|w| !is_castle_block_wall(w.item_id) && (i32::from(w.z) - wz).abs() <= 4)
}

/// 檢查門扇前後通行格是否被牆體或不可通行靜態物件封死
fn is_passage_blocked(assets: &AssetManager, map_id: u8, x: i32, y: i32, wall_z: i32) -> bool {
    let Some(col) = assets.query_tile(map_id, x, y) else {
        return true;
    };
    col.statics.iter().any(|s| {
        if (s.flags & (tile_flags::IMPASSABLE | tile_flags::WALL)) == 0 {
            return false;
        }
        let sz = i32::from(s.z);
        let top = sz + i32::from(s.height).max(1);
        sz < wall_z + 16 && top > wall_z
    })
}

/// 檢查厚牆內外緣（通行方向 ±1 格）是否已有 `doors.cfg` 既有門，避免重複生成雙排門
fn has_existing_door_nearby(
    existing_by_xy: &HashMap<(u8, i32, i32), Vec<i8>>,
    spec: &GeneratedDoorSpec,
) -> bool {
    let offsets: [(i32, i32); 3] = if spec.facing.is_east_west() {
        [(0, 0), (0, -1), (0, 1)]
    } else {
        [(0, 0), (-1, 0), (1, 0)]
    };
    offsets.into_iter().any(|(dx, dy)| {
        existing_by_xy
            .get(&(spec.map_id, spec.x + dx, spec.y + dy))
            .is_some_and(|zs| {
                zs.iter()
                    .any(|&ez| (i32::from(ez) - i32::from(spec.z)).abs() <= 4)
            })
    })
}

/// 驗證該格是否為可放置門扇的合法開口，並回傳對齊地面／地板的 Z 軸高度
fn resolve_door_opening_z(
    assets: &AssetManager,
    map_id: u8,
    x: i32,
    y: i32,
    wall_z: i32,
) -> Option<i8> {
    let col = assets.query_tile(map_id, x, y)?;

    // 樓梯／石階（BRIDGE）不可生成門扇
    let has_stairs = col.statics.iter().any(|s| {
        if (s.flags & tile_flags::BRIDGE) == 0 {
            return false;
        }
        let sz = i32::from(s.z);
        let top = sz + i32::from(s.height).max(1);
        sz < wall_z + 16 && top > wall_z - 2
    });
    if has_stairs {
        return None;
    }

    // 檢查門扇本身站立區間 [wall_z, wall_z + 16) 內不可有 IMPASSABLE 靜態物件
    // （僅帶 WALL 而無 IMPASSABLE 的拱門／門楣為合法門框，不應阻擋門扇生成）
    let blocked_in_opening = col.statics.iter().any(|s| {
        if (s.flags & tile_flags::IMPASSABLE) == 0 {
            return false;
        }
        let sz = i32::from(s.z);
        let top = sz + i32::from(s.height).max(1);
        sz < wall_z + 16 && top > wall_z
    });
    if blocked_in_opening {
        return None;
    }

    let surfaces = AssetManager::resolve_walkable_surfaces(&col);
    if let Some(surface_z) = surfaces
        .into_iter()
        .filter(|&sz| (i32::from(sz) - wall_z).abs() <= 5)
        .min_by_key(|&sz| (i32::from(sz) - wall_z).abs())
    {
        return Some(surface_z);
    }

    // `world-map.rpx` 佔位地表（land.z=0）上方的高地或二樓建築開口，若本身無不可通行
    // 阻擋且地表非水域／不可通行，則安全採用牆底基準高度 `wall_z` 生成門扇。
    let land_impassable = (col.land.flags & (tile_flags::IMPASSABLE | tile_flags::WET)) != 0;
    if col.land.is_placeholder() && !land_impassable {
        return i8::try_from(wall_z).ok();
    }

    None
}

fn build_door_spec(map_id: u8, x: i32, y: i32, z: i8, facing: DoorFacing) -> GeneratedDoorSpec {
    let (closed_id, open_id, open_offset_dx, open_offset_dy) =
        facing.spec_for_base(DEFAULT_WORLD_DOOR_BASE_ID);
    GeneratedDoorSpec {
        map_id,
        x,
        y,
        z,
        facing,
        closed_id,
        open_id,
        open_offset_dx,
        open_offset_dy,
    }
}

fn spawn_generated_door(world: &mut World, spec: &GeneratedDoorSpec) {
    let mut item = Item::new(spec.closed_id, "Wooden Door");
    item.movable = false;

    let entity = world
        .spawn((
            Transform::new(
                Vec3::new(spec.x as f32, spec.y as f32, f32::from(spec.z)),
                spec.map_id,
                0,
            ),
            item,
            ItemLocation::Ground,
            DoorComponent {
                closed_id: spec.closed_id,
                open_id: spec.open_id,
                open_offset_dx: spec.open_offset_dx,
                open_offset_dy: spec.open_offset_dy,
                is_open: false,
                locked: false,
                lock_id: 0,
                key_id: 0,
                auto_close_at: None,
            },
            Tag("world_door:generated".to_string()),
            NetworkSync::default(),
        ))
        .id();

    world.init_resource::<EntityMappingManager>();
    let serial = world
        .resource_mut::<EntityMappingManager>()
        .register_item(entity);
    world.entity_mut(entity).insert(NetworkSerial::new(serial));

    if let Some(mut blockers) = world.get_resource_mut::<DoorBlockers>() {
        blockers.set_span(
            spec.x,
            spec.y,
            spec.map_id,
            spec.z,
            DoorBlockers::DOOR_HEIGHT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{LandTileSample, MemoryTerrain, StaticTileSample, TileColumn};
    use std::path::Path;

    fn wall_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 3,
                z,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0034,
                z,
                height: 20,
                hue: 0,
                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
            }],
        }
    }

    fn floor_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 3,
                z,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x04B7,
                z,
                height: 0,
                hue: 0,
                flags: tile_flags::SURFACE,
            }],
        }
    }

    #[test]
    fn generates_single_and_double_doors_in_memory_terrain() {
        // 東西向牆在 y=10，單格門在 (12, 10)；南北向牆在 x=20，雙格門在 (20, 12..=13)
        let mut mem = MemoryTerrain::new().with_flat_map(0, 128, 128, 5);
        for x in 10..=14 {
            if x != 12 {
                mem = mem.with_tile(0, x, 10, wall_col(5));
            } else {
                mem = mem.with_tile(0, x, 10, floor_col(5));
            }
        }
        for y in 10..=15 {
            if y != 12 && y != 13 {
                mem = mem.with_tile(0, 20, y, wall_col(5));
            } else {
                mem = mem.with_tile(0, 20, y, floor_col(5));
            }
        }

        let assets = AssetManager::from_memory_terrain(mem);
        let mut world = World::new();
        world.insert_resource(DoorBlockers::default());

        let report = generate_world_doors(&mut world, assets.as_ref());
        assert_eq!(report.generated, 3, "應生成 1 扇單門 + 2 扇雙開門");

        let mut query =
            world.query::<(&Transform, &DoorComponent, &ItemLocation, &NetworkSerial)>();
        let doors: Vec<(i32, i32, i8, u16, i32, i32)> = query
            .iter(&world)
            .map(|(t, d, loc, ser)| {
                assert_eq!(*loc, ItemLocation::Ground);
                assert_ne!(ser.serial, 0);
                (
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    t.position.z.round() as i8,
                    d.closed_id,
                    d.open_offset_dx,
                    d.open_offset_dy,
                )
            })
            .collect();

        assert!(doors.contains(&(12, 10, 5, 0x06A5, -1, 1)));
        assert!(doors.contains(&(20, 12, 5, 0x06B3, 0, -1)));
        assert!(doors.contains(&(20, 13, 5, 0x06B1, 0, 0)));

        // 重複呼叫必須冪等
        let second = generate_world_doors(&mut world, assets.as_ref());
        assert_eq!(second.generated, 0);
        assert_eq!(second.skipped_existing, 3);
    }

    #[test]
    fn infer_door_open_spec_matches_standard_table() {
        // 驗證全部 8 個標準 DoorFacing 偏移（對齊 ServUO BaseDoor.m_Offsets）
        assert_eq!(infer_door_open_spec(0x06A5), (0x06A6, -1, 1)); // WestCW
        assert_eq!(infer_door_open_spec(0x06A7), (0x06A8, 1, 1)); // EastCCW
        assert_eq!(infer_door_open_spec(0x06A9), (0x06AA, -1, 0)); // WestCCW
        assert_eq!(infer_door_open_spec(0x06AB), (0x06AC, 1, -1)); // EastCW
        assert_eq!(infer_door_open_spec(0x06AD), (0x06AE, 1, 1)); // SouthCW
        assert_eq!(infer_door_open_spec(0x06AF), (0x06B0, 1, -1)); // NorthCCW
        assert_eq!(infer_door_open_spec(0x06B1), (0x06B2, 0, 0)); // SouthCCW
        assert_eq!(infer_door_open_spec(0x06B3), (0x06B4, 0, -1)); // NorthCW
        // Secret Light Wood Door (0x0354) 與 Barred Metal Door (0x0685)
        assert_eq!(infer_door_open_spec(0x0354), (0x0355, -1, 1));
        assert_eq!(infer_door_open_spec(0x0356), (0x0357, 1, 1));
        assert_eq!(infer_door_open_spec(0x0685), (0x0686, -1, 1));
        // SE 滑門 (0x2A05..=0x2A1C)
        assert_eq!(infer_door_open_spec(0x2A05), (0x2A06, -1, 0));
        assert_eq!(infer_door_open_spec(0x2A07), (0x2A08, 1, 0));
        assert_eq!(infer_door_open_spec(0x2A09), (0x2A0A, 0, 1));
        assert_eq!(infer_door_open_spec(0x2A0B), (0x2A0C, 0, -1));
    }

    #[test]
    fn skips_hollow_parallel_stone_walls_stairs_and_castle_blocks() {
        let mut mem = MemoryTerrain::new().with_flat_map(0, 128, 128, 5);

        // 1) 空心雙排平行石牆（x=10 與 x=12 皆為連續南北牆，中間 x=11 不應生門）
        for y in 10..=20 {
            mem = mem.with_tile(0, 10, y, wall_col(5));
            mem = mem.with_tile(0, 11, y, floor_col(5));
            mem = mem.with_tile(0, 12, y, wall_col(5));
        }

        // 2) 帶有樓梯（BRIDGE）的開口（x=32, y=10 不應生門）
        for x in 30..=34 {
            if x != 32 {
                mem = mem.with_tile(0, x, 10, wall_col(5));
            } else {
                mem = mem.with_tile(
                    0,
                    x,
                    10,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 3,
                            z: 5,
                            flags: 0,
                        },
                        statics: vec![StaticTileSample {
                            item_id: 0x0750,
                            z: 5,
                            height: 10,
                            hue: 0,
                            flags: tile_flags::SURFACE | tile_flags::BRIDGE,
                        }],
                    },
                );
            }
        }

        // 3) 城堡實心石牆方塊 (0x0080) 夾出的開放城門洞不應自動生門
        let castle_block = TileColumn {
            land: LandTileSample {
                terrain_id: 3,
                z: 5,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0080,
                z: 5,
                height: 22,
                hue: 0,
                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
            }],
        };
        for x in 50..=54 {
            if x != 52 {
                mem = mem.with_tile(0, x, 10, castle_block.clone());
            } else {
                mem = mem.with_tile(0, x, 10, floor_col(5));
            }
        }

        let assets = AssetManager::from_memory_terrain(mem);
        let mut world = World::new();
        let report = generate_world_doors(&mut world, assets.as_ref());
        assert_eq!(
            report.generated, 0,
            "空心平行石牆、石階梯與城堡實心石塊門洞皆不應自動生成木門"
        );
    }

    #[test]
    fn real_world_assets_generates_britain_bank_doors_without_plaza_false_positives() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }

        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");
        let mut world = World::new();
        let report = generate_world_doors(&mut world, assets.as_ref());
        assert!(
            report.generated > 100,
            "全圖應生成大量建築門扇，實際僅 {}",
            report.generated
        );

        let mut query = world.query_filtered::<&Transform, With<DoorComponent>>();
        let map0_doors: HashSet<(i32, i32)> = query
            .iter(&world)
            .filter(|t| t.map_id == 0)
            .map(|t| (t.position.x.round() as i32, t.position.y.round() as i32))
            .collect();

        // Britain Bank 真實門框位置
        assert!(
            map0_doors.contains(&(1429, 1684)),
            "Britain Bank 西側入口 (1429, 1684) 應生成門扇"
        );
        assert!(
            map0_doors.contains(&(1427, 1682)),
            "Britain Bank 北側入口 (1427, 1682) 應生成門扇"
        );

        // Britain 出生點石板路廣場不應誤生門
        let plaza_doors = map0_doors
            .iter()
            .filter(|&&(x, y)| (1490..=1502).contains(&x) && (1624..=1635).contains(&y))
            .count();
        assert_eq!(plaza_doors, 0, "Britain 出生點廣場不應誤生門扇");

        // 經典地下城與下水道區塊 (x >= 5120 && y < 2304) 不應誤生城鎮木門
        let dungeon_doors = map0_doors
            .iter()
            .filter(|&&(x, y)| x >= CLASSIC_DUNGEON_MIN_X && y < CLASSIC_DUNGEON_MAX_Y)
            .count();
        assert_eq!(
            dungeon_doors, 0,
            "Felucca 地下城與下水道座標空間不應自動生成城鎮木門"
        );

        // Lord British's Castle 與 Blackthorn Castle 範圍不應由自動生成器額外補門（交由 doors.cfg 管理）
        let castle_auto_doors = map0_doors
            .iter()
            .filter(|&&(x, y)| {
                (LORD_BRITISH_CASTLE_X_RANGE.contains(&x)
                    && LORD_BRITISH_CASTLE_Y_RANGE.contains(&y))
                    || (BLACKTHORN_CASTLE_X_RANGE.contains(&x)
                        && BLACKTHORN_CASTLE_Y_RANGE.contains(&y))
            })
            .count();
        assert_eq!(
            castle_auto_doors, 0,
            "Lord British's Castle 與 Blackthorn Castle 不應由自動生成器多餘生成木門"
        );

        // Trinsic 城牆頂部通道 (1821, 2686..=2693) 不應出現連排木門
        let trinsic_wall_doors = map0_doors
            .iter()
            .filter(|&&(x, y)| x == 1821 && (2686..=2693).contains(&y))
            .count();
        assert_eq!(
            trinsic_wall_doors, 0,
            "Trinsic 城牆頂部不應自動生成連排木門"
        );

        assert!(
            !map0_doors.contains(&(1501, 1687)),
            "Britain 酒館開放入口 (1501, 1687) 不應額外生成門扇"
        );
    }

    #[test]
    fn skips_classic_dungeon_coordinates_and_dungeon_regions() {
        use crate::core::world_facet_loader::FacetRegionRect;

        let mut mem = MemoryTerrain::new().with_flat_map(0, 7168, 4096, 5);
        // 1) 地下城座標空間 (x=5500, y=1000) 的牆開口不應生門
        for x in 5498..=5502 {
            if x != 5500 {
                mem = mem.with_tile(0, x, 1000, wall_col(5));
            } else {
                mem = mem.with_tile(0, x, 1000, floor_col(5));
            }
        }
        // 2) 地表座標 (x=200, y=200) 但被 RegionCatalog 標示為 DungeonRegion / Sewer 不應生門
        for x in 198..=202 {
            if x != 200 {
                mem = mem.with_tile(0, x, 200, wall_col(5));
            } else {
                mem = mem.with_tile(0, x, 200, floor_col(5));
            }
        }
        // 3) 地表城鎮座標 (x=100, y=100) 應正常生門
        for x in 98..=102 {
            if x != 100 {
                mem = mem.with_tile(0, x, 100, wall_col(5));
            } else {
                mem = mem.with_tile(0, x, 100, floor_col(5));
            }
        }

        let assets = AssetManager::from_memory_terrain(mem);
        let mut catalog = WorldRegionsCatalog::default();
        catalog.by_map.insert(
            0,
            vec![FacetRegionEntry {
                name: "Britain Sewers".to_string(),
                region_type: "DungeonRegion".to_string(),
                priority: 50,
                guards_disabled: false,
                rects: vec![FacetRegionRect {
                    x: 190,
                    y: 190,
                    width: 20,
                    height: 20,
                }],
                go_x: None,
                go_y: None,
                go_z: None,
                music: None,
            }],
        );

        let mut world = World::new();
        world.insert_resource(catalog);
        let report = generate_world_doors(&mut world, assets.as_ref());
        assert_eq!(report.generated, 1, "僅城鎮開口 (100, 100) 應生成門扇");

        let mut query = world.query_filtered::<&Transform, With<DoorComponent>>();
        let tf = query.single(&world).expect("應僅生成 1 扇城鎮門");
        assert_eq!((tf.position.x as i32, tf.position.y as i32), (100, 100));
    }
}
