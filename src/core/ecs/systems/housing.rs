//! 房屋地契放置驗證（`T-04-01`）：可建屋區、地形平整度、佔地重疊與障礙物檢核。
//! `T-04-02` 將以此驗證結果生成 Multi 實體群。

use std::collections::{HashMap, HashSet};
use std::fmt;

use bevy_ecs::prelude::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::core::asset_manager::{SharedAssetManager, tile_flags};
use crate::core::ecs::components::{Item, Mobile, Player, Transform};
use crate::core::ecs::systems::housing_items::{
    HouseItemLockComponent, HouseLockdownComponent, HouseSecureComponent,
};
use crate::core::ecs::systems::housing_multi::{
    HouseComponent, HousePartComponent, HouseRegistry, despawn_house,
};
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    BANK_BOX_MAX_ITEMS, BANK_BOX_MAX_WEIGHT, BankBox, ITEM_ID_BANK_BOX, ItemLocation,
    bank_box_serial, layer,
};
use crate::core::region::MapFacet as RegionMapFacet;
use crate::core::spatial::system::SpatialIndex;

/// 佔地外圍緩衝格數（`[待確認規格]`；ServUO `HousePlacement.YardSize` 為 5，本專案暫採 1）
pub const DEFAULT_YARD_BUFFER_TILES: i32 = 1;
/// 地形平整度容許高度差（`[待確認規格]`）
pub const DEFAULT_MAX_Z_DELTA: i8 = 2;

/// ServUO `RoadIDs` 基準道路地表清單（`[待確認規格]`）
const DEFAULT_ROAD_TERRAIN_IDS: [u16; 19] = [
    0x0071, 0x0078, 0x00E8, 0x00EB, 0x07AE, 0x07B1, 0x3FF4, 0x3FF8, 0x3FF9, 0x3FFA, 0x3FFB, 0x0442,
    0x0479, 0x0501, 0x0510, 0x0009, 0x0015, 0x0150, 0x015C,
];

/// 單一房屋 Multi 之佔地尺寸規格
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseMultiSpec {
    pub multi_id: u16,
    /// X 軸左右各延伸格數（總寬 = 2*half_width+1）
    pub half_width: i32,
    /// Y 軸前後各延伸格數（總長 = 2*half_length+1）
    pub half_length: i32,
}

impl HouseMultiSpec {
    #[must_use]
    pub const fn new(multi_id: u16, half_width: i32, half_length: i32) -> Self {
        Self {
            multi_id,
            half_width,
            half_length,
        }
    }

    /// 佔地格點（不含緩衝）
    #[must_use]
    pub fn footprint_tiles(&self, center_x: i32, center_y: i32) -> Vec<(i32, i32)> {
        let mut tiles = Vec::new();
        for dx in -self.half_width..=self.half_width {
            for dy in -self.half_length..=self.half_length {
                tiles.push((center_x + dx, center_y + dy));
            }
        }
        tiles
    }

    /// 佔地 + 外圍 buffer 格點（buffer <= 0 時等同 footprint）
    #[must_use]
    pub fn check_tiles(&self, center_x: i32, center_y: i32, buffer_tiles: i32) -> Vec<(i32, i32)> {
        let buffer = buffer_tiles.max(0);
        if buffer == 0 {
            return self.footprint_tiles(center_x, center_y);
        }
        let half_width = self.half_width + buffer;
        let half_length = self.half_length + buffer;
        let mut tiles = Vec::new();
        for dx in -half_width..=half_width {
            for dy in -half_length..=half_length {
                tiles.push((center_x + dx, center_y + dy));
            }
        }
        tiles
    }
}

/// 房屋放置可設定參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HousePlacementConfig {
    pub yard_buffer_tiles: i32,
    pub max_z_delta: i8,
    /// 是否要求佔地全部落於 `allow_housing == true` 的區域（預設 true）
    pub require_housing_region: bool,
    /// 是否拒絕道路地表（預設 true）
    pub reject_road_tiles: bool,
    /// 道路地表 terrain id（`[待確認規格]`，預設 ServUO `RoadIDs` 清單）
    pub road_terrain_ids: Vec<u16>,
    /// 成功放置時是否消耗地契（預設 true，供 `T-04-02` 使用）
    pub consume_deed_on_success: bool,
    /// 以 multi_id 覆寫地契自帶的尺寸規格
    pub override_specs: HashMap<u16, HouseMultiSpec>,
}

impl Default for HousePlacementConfig {
    fn default() -> Self {
        Self {
            yard_buffer_tiles: DEFAULT_YARD_BUFFER_TILES,
            max_z_delta: DEFAULT_MAX_Z_DELTA,
            require_housing_region: true,
            reject_road_tiles: true,
            road_terrain_ids: DEFAULT_ROAD_TERRAIN_IDS.to_vec(),
            consume_deed_on_success: true,
            override_specs: HashMap::new(),
        }
    }
}

impl HousePlacementConfig {
    /// 取得指定地契生效的 Multi 規格（`override_specs` 優先）
    #[must_use]
    pub fn spec_for(&self, deed: &HouseDeedComponent) -> HouseMultiSpec {
        self.override_specs
            .get(&deed.spec.multi_id)
            .copied()
            .unwrap_or(deed.spec)
    }
}

/// 房屋地契組件（附掛於地契物品實體）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseDeedComponent {
    pub spec: HouseMultiSpec,
    /// 若為 Some(serial)，僅允許該角色放置
    pub bound_owner_serial: Option<u32>,
}

/// 作用中的放置預覽（附掛於玩家實體）
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct HousePlacementPreview {
    pub deed_entity: Entity,
    pub multi_id: u16,
    pub map_id: u8,
    pub center_x: i32,
    pub center_y: i32,
    pub valid: bool,
    /// 最近一次驗證失敗原因（成功為 None）
    pub last_error: Option<HousePlacementError>,
}

/// 通過驗證、可供 `T-04-02` 生成房屋的結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedHousePlacement {
    pub deed_entity: Entity,
    pub deed_serial: u32,
    pub multi_id: u16,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    /// 佔地格點（不含緩衝）
    pub footprint: Vec<(i32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HousePlacementError {
    InvalidDeedEntity,
    NotAHouseDeed,
    DeedEmpty,
    UnauthorizedActor,
    NoTerrainData {
        map_id: u8,
    },
    OutOfBounds {
        map_id: u8,
        x: i32,
        y: i32,
    },
    NotInHousingRegion {
        x: i32,
        y: i32,
    },
    NotFlatTerrain {
        map_id: u8,
        x: i32,
        y: i32,
        z: i8,
        expected_z: i8,
    },
    BlockingLandTile {
        map_id: u8,
        x: i32,
        y: i32,
        terrain_id: u16,
    },
    BlockingStatic {
        map_id: u8,
        x: i32,
        y: i32,
        item_id: u16,
    },
    FootprintObstructed {
        x: i32,
        y: i32,
    },
    OverlapsExistingHouse {
        x: i32,
        y: i32,
        house_id: u64,
    },
    NoActivePreview,
}

/// 已放置房屋佔地登記表（供重疊檢核；`T-04-02` 放置／拆除時維護）
///
/// `occupied` 記錄完整佔地（禁止其他房屋重疊）；`collision` 僅記錄牆體等會阻擋
/// 移動的組件格點，供移動碰撞層查詢（門扇另由 `T-01-06` [`DoorBlockers`] 依開關狀態維護）。
#[derive(Resource, Debug, Clone, Default)]
pub struct HouseBlockers {
    occupied: HashMap<(i32, i32, u8), u64>,
    collision: HashMap<(i32, i32, u8), u64>,
}

impl HouseBlockers {
    /// 查詢指定格點所屬房屋 ID
    #[must_use]
    pub fn house_at(&self, x: i32, y: i32, map_id: u8) -> Option<u64> {
        self.occupied.get(&(x, y, map_id)).copied()
    }

    /// 查詢指定格點是否被房屋牆體等固定組件阻擋移動
    #[must_use]
    pub fn is_blocked(&self, x: i32, y: i32, map_id: u8) -> bool {
        self.collision.contains_key(&(x, y, map_id))
    }

    /// 查詢指定格點所屬的碰撞阻擋房屋 ID
    #[must_use]
    pub fn collision_house_at(&self, x: i32, y: i32, map_id: u8) -> Option<u64> {
        self.collision.get(&(x, y, map_id)).copied()
    }

    /// 登記房屋佔地格點
    pub fn register_footprint(&mut self, house_id: u64, map_id: u8, footprint: &[(i32, i32)]) {
        for &(x, y) in footprint {
            self.occupied.insert((x, y, map_id), house_id);
        }
    }

    /// 登記房屋會阻擋移動的組件格點
    pub fn register_collision(&mut self, house_id: u64, map_id: u8, tiles: &[(i32, i32)]) {
        for &(x, y) in tiles {
            self.collision.insert((x, y, map_id), house_id);
        }
    }

    /// 移除指定房屋的所有佔地與碰撞登記
    pub fn unregister_house(&mut self, house_id: u64) {
        self.occupied.retain(|_, id| *id != house_id);
        self.collision.retain(|_, id| *id != house_id);
    }
}

/// 完整驗證：區域 → 地形（平整度／道路／水域／不可通行）→ HouseBlockers → DoorBlockers → 實體障礙。
/// 回傳中心格 land.z。區域與地形僅套用 footprint；阻擋物／既有佔地／實體障礙套用 check_tiles（含 buffer）。
pub fn validate_house_placement(
    world: &World,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    spec: &HouseMultiSpec,
    config: &HousePlacementConfig,
    ignore_entities: &[Entity],
) -> Result<i8, HousePlacementError> {
    let outcome = validate_house_placement_inner(
        world,
        map_id,
        center_x,
        center_y,
        spec,
        config,
        ignore_entities,
    );
    if let Err(ref err) = outcome {
        // 僅失敗時記錄，避免放置預覽高頻查詢洗版
        debug!(
            map_id,
            center_x,
            center_y,
            multi_id = spec.multi_id,
            ?err,
            "房屋放置驗證失敗"
        );
    }
    outcome
}

fn validate_house_placement_inner(
    world: &World,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    spec: &HouseMultiSpec,
    config: &HousePlacementConfig,
    ignore_entities: &[Entity],
) -> Result<i8, HousePlacementError> {
    let Some(assets) = world.get_resource::<SharedAssetManager>() else {
        return Err(HousePlacementError::NoTerrainData { map_id });
    };
    let Some((width, height)) = assets.0.terrain_map_dimensions(map_id) else {
        return Err(HousePlacementError::NoTerrainData { map_id });
    };
    let Ok(facet) = RegionMapFacet::try_from(map_id) else {
        return Err(HousePlacementError::NoTerrainData { map_id });
    };
    let max_x = i32::from(width);
    let max_y = i32::from(height);

    // 中心格必為 footprint 成員，先取得平整度基準高度
    let Some(center_column) = assets.0.query_tile(map_id, center_x, center_y) else {
        return Err(HousePlacementError::OutOfBounds {
            map_id,
            x: center_x,
            y: center_y,
        });
    };
    let expected_z = center_column.land.z;

    let region_registry = world.get_resource::<RegionRegistryResource>();
    if config.require_housing_region && region_registry.is_none() {
        // 安全拒絕：缺少區域資料時不得放行建屋
        return Err(HousePlacementError::NotInHousingRegion {
            x: center_x,
            y: center_y,
        });
    }

    // 1. 佔地格：區域規則 + 地形（越界／水域／道路／平整度／不可通行靜態）
    for (x, y) in spec.footprint_tiles(center_x, center_y) {
        if x < 0 || y < 0 || x >= max_x || y >= max_y {
            return Err(HousePlacementError::OutOfBounds { map_id, x, y });
        }

        if config.require_housing_region {
            let Some(registry) = region_registry else {
                return Err(HousePlacementError::NotInHousingRegion { x, y });
            };
            let (Ok(tile_x), Ok(tile_y)) = (u16::try_from(x), u16::try_from(y)) else {
                return Err(HousePlacementError::OutOfBounds { map_id, x, y });
            };
            if !registry.0.rules_at(facet, tile_x, tile_y).allow_housing {
                return Err(HousePlacementError::NotInHousingRegion { x, y });
            }
        }

        let Some(column) = assets.0.query_tile(map_id, x, y) else {
            return Err(HousePlacementError::OutOfBounds { map_id, x, y });
        };

        if (column.land.flags & (tile_flags::WET | tile_flags::IMPASSABLE)) != 0
            || (config.reject_road_tiles
                && config.road_terrain_ids.contains(&column.land.terrain_id))
        {
            return Err(HousePlacementError::BlockingLandTile {
                map_id,
                x,
                y,
                terrain_id: column.land.terrain_id,
            });
        }

        let z_delta = i32::from(column.land.z) - i32::from(expected_z);
        if z_delta.abs() > i32::from(config.max_z_delta) {
            return Err(HousePlacementError::NotFlatTerrain {
                map_id,
                x,
                y,
                z: column.land.z,
                expected_z,
            });
        }

        // `[待確認規格]`：暫不區分 WET 靜態，凡不可通行靜態即視為障礙
        if let Some(blocking) = column
            .statics
            .iter()
            .find(|sample| (sample.flags & tile_flags::IMPASSABLE) != 0)
        {
            return Err(HousePlacementError::BlockingStatic {
                map_id,
                x,
                y,
                item_id: blocking.item_id,
            });
        }
    }

    // 2. 佔地 + 緩衝格：既有房屋與關閉中的門扇阻擋
    let check_tiles = spec.check_tiles(center_x, center_y, config.yard_buffer_tiles);
    let house_blockers = world.get_resource::<HouseBlockers>();
    let door_blockers = world.get_resource::<DoorBlockers>();
    for &(x, y) in &check_tiles {
        if x < 0 || y < 0 || x >= max_x || y >= max_y {
            return Err(HousePlacementError::OutOfBounds { map_id, x, y });
        }
        if let Some(house_id) = house_blockers.and_then(|hb| hb.house_at(x, y, map_id)) {
            return Err(HousePlacementError::OverlapsExistingHouse { x, y, house_id });
        }
        if door_blockers.is_some_and(|db| db.is_blocked(x, y, map_id)) {
            return Err(HousePlacementError::FootprintObstructed { x, y });
        }
    }

    // 3. 實體障礙：佔地內不可移動物品、玩家或其他生物
    let check_set: HashSet<(i32, i32)> = check_tiles.iter().copied().collect();
    // `&World` 下無法建立可變 `QueryState`，改以只讀 `try_query` 走訪所有具 `Transform` 的實體
    if let Some(mut entity_query) = world.try_query::<(Entity, &Transform)>() {
        for (entity, transform) in entity_query.iter(world) {
            if ignore_entities.contains(&entity) {
                continue;
            }
            if transform.map_id != map_id {
                continue;
            }
            let tile_x = transform.position.x.round() as i32;
            let tile_y = transform.position.y.round() as i32;
            if !check_set.contains(&(tile_x, tile_y)) {
                continue;
            }
            let blocks_as_item = world.get::<Item>(entity).is_some_and(|item| !item.movable);
            let is_actor =
                world.get::<Player>(entity).is_some() || world.get::<Mobile>(entity).is_some();
            if blocks_as_item || is_actor {
                return Err(HousePlacementError::FootprintObstructed {
                    x: tile_x,
                    y: tile_y,
                });
            }
        }
    }

    Ok(expected_z)
}

/// 由玩家身上地契啟動預覽：驗證地契實體／amount>0／owner 綁定，以玩家目前座標建立預覽並掛上
/// `HousePlacementPreview`。地契層級錯誤回 Err（不掛預覽）；位置不合法仍回 Ok（`valid == false`、`last_error` 有值）。
pub fn begin_house_placement(
    world: &mut World,
    player: Entity,
    deed_entity: Entity,
) -> Result<HousePlacementPreview, HousePlacementError> {
    let (deed, player_transform, player_id, config) = {
        let Ok(deed_ref) = world.get_entity(deed_entity) else {
            return Err(HousePlacementError::NotAHouseDeed);
        };
        let Some(deed_item) = deed_ref.get::<Item>() else {
            return Err(HousePlacementError::NotAHouseDeed);
        };
        if deed_item.amount == 0 {
            return Err(HousePlacementError::DeedEmpty);
        }
        let Some(deed) = deed_ref.get::<HouseDeedComponent>().cloned() else {
            return Err(HousePlacementError::NotAHouseDeed);
        };
        let Ok(player_ref) = world.get_entity(player) else {
            return Err(HousePlacementError::InvalidDeedEntity);
        };
        let Some(player_transform) = player_ref.get::<Transform>().cloned() else {
            return Err(HousePlacementError::InvalidDeedEntity);
        };
        let Some(player_component) = player_ref.get::<Player>() else {
            return Err(HousePlacementError::UnauthorizedActor);
        };
        let player_id = player_component.player_id;
        let config = world
            .get_resource::<HousePlacementConfig>()
            .cloned()
            .unwrap_or_default();
        (deed, player_transform, player_id, config)
    };

    if let Some(bound_owner) = deed.bound_owner_serial
        && bound_owner != player_id
    {
        return Err(HousePlacementError::UnauthorizedActor);
    }

    let map_id = player_transform.map_id;
    let center_x = player_transform.position.x.round() as i32;
    let center_y = player_transform.position.y.round() as i32;
    let spec = config.spec_for(&deed);
    let ignore = [player, deed_entity];

    let (valid, last_error) = match validate_house_placement(
        world, map_id, center_x, center_y, &spec, &config, &ignore,
    ) {
        Ok(_) => (true, None),
        Err(err) => (false, Some(err)),
    };

    let preview = HousePlacementPreview {
        deed_entity,
        multi_id: spec.multi_id,
        map_id,
        center_x,
        center_y,
        valid,
        last_error,
    };

    if let Ok(mut player_entity) = world.get_entity_mut(player) {
        player_entity.insert(preview.clone());
    } else {
        return Err(HousePlacementError::InvalidDeedEntity);
    }

    Ok(preview)
}

/// 更新預覽座標並重新驗證（供 `0x6C` 目標游標回報使用）。無作用中預覽 → Err(NoActivePreview)。
pub fn update_house_placement_preview(
    world: &mut World,
    player: Entity,
    map_id: u8,
    x: i32,
    y: i32,
) -> Result<HousePlacementPreview, HousePlacementError> {
    let Some(preview) = world
        .get_entity(player)
        .ok()
        .and_then(|player_ref| player_ref.get::<HousePlacementPreview>().cloned())
    else {
        return Err(HousePlacementError::NoActivePreview);
    };

    let (deed, config) = {
        let Some(deed) = world
            .get_entity(preview.deed_entity)
            .ok()
            .and_then(|deed_ref| deed_ref.get::<HouseDeedComponent>().cloned())
        else {
            return Err(HousePlacementError::NotAHouseDeed);
        };
        let config = world
            .get_resource::<HousePlacementConfig>()
            .cloned()
            .unwrap_or_default();
        (deed, config)
    };

    let spec = config.spec_for(&deed);
    let ignore = [player, preview.deed_entity];
    let (valid, last_error) =
        match validate_house_placement(world, map_id, x, y, &spec, &config, &ignore) {
            Ok(_) => (true, None),
            Err(err) => (false, Some(err)),
        };

    let updated = HousePlacementPreview {
        deed_entity: preview.deed_entity,
        multi_id: spec.multi_id,
        map_id,
        center_x: x,
        center_y: y,
        valid,
        last_error,
    };

    if let Ok(mut player_entity) = world.get_entity_mut(player)
        && let Some(mut component) = player_entity.get_mut::<HousePlacementPreview>()
    {
        component.map_id = updated.map_id;
        component.center_x = updated.center_x;
        component.center_y = updated.center_y;
        component.valid = updated.valid;
        component.last_error = updated.last_error.clone();
    }

    Ok(updated)
}

/// 以目前預覽狀態重新驗證；僅有效時回傳 `VerifiedHousePlacement`（供 `T-04-02`）。
/// 無作用中預覽 → Err(NoActivePreview)；驗證失敗 → 回傳對應錯誤且預覽 `valid = false`。
pub fn confirm_house_placement(
    world: &mut World,
    player: Entity,
) -> Result<VerifiedHousePlacement, HousePlacementError> {
    let Some(preview) = world
        .get_entity(player)
        .ok()
        .and_then(|player_ref| player_ref.get::<HousePlacementPreview>().cloned())
    else {
        return Err(HousePlacementError::NoActivePreview);
    };

    let (deed, config) = {
        let Some(deed) = world
            .get_entity(preview.deed_entity)
            .ok()
            .and_then(|deed_ref| deed_ref.get::<HouseDeedComponent>().cloned())
        else {
            return Err(HousePlacementError::NotAHouseDeed);
        };
        let config = world
            .get_resource::<HousePlacementConfig>()
            .cloned()
            .unwrap_or_default();
        (deed, config)
    };

    let spec = config.spec_for(&deed);
    let ignore = [player, preview.deed_entity];
    let outcome = validate_house_placement(
        world,
        preview.map_id,
        preview.center_x,
        preview.center_y,
        &spec,
        &config,
        &ignore,
    );

    let (valid, last_error) = match &outcome {
        Ok(_) => (true, None),
        Err(err) => (false, Some(err.clone())),
    };

    if let Ok(mut player_entity) = world.get_entity_mut(player)
        && let Some(mut component) = player_entity.get_mut::<HousePlacementPreview>()
    {
        component.valid = valid;
        component.last_error = last_error;
    }

    let z = outcome?;

    let deed_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(preview.deed_entity))
        .ok_or(HousePlacementError::NotAHouseDeed)?;

    Ok(VerifiedHousePlacement {
        deed_entity: preview.deed_entity,
        deed_serial,
        multi_id: spec.multi_id,
        map_id: preview.map_id,
        x: preview.center_x,
        y: preview.center_y,
        z,
        footprint: spec.footprint_tiles(preview.center_x, preview.center_y),
    })
}

/// 移除預覽；回傳是否確實有預覽被移除。
pub fn cancel_house_placement(world: &mut World, player: Entity) -> bool {
    let had_preview = world
        .get_entity(player)
        .ok()
        .is_some_and(|player_ref| player_ref.contains::<HousePlacementPreview>());
    if !had_preview {
        return false;
    }
    if let Ok(mut player_entity) = world.get_entity_mut(player) {
        player_entity.remove::<HousePlacementPreview>();
        true
    } else {
        false
    }
}

/// 安全回收箱圖形（`[待確認規格]`）
pub const HOUSE_RECOVERY_CONTAINER_ITEM_ID: u16 = 0x0E3C;

/// 強制拆除房屋回收摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HouseDemolitionSummary {
    /// 房屋持久化 ID
    pub house_id: u64,
    /// 房屋擁有者網絡序列號
    pub owner_serial: u32,
    /// 實際移除的 ECS 實體數
    pub removed_entities: usize,
    /// 回收的物件根數
    pub recovered_items: usize,
    /// 回收物件中的容器數
    pub recovered_containers: usize,
    /// 是否送入屋主銀行箱
    pub refunded_to_bank: bool,
    /// 回收目標容器序列號
    pub target_container_serial: u32,
}

/// 強制拆除房屋錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HouseRecoveryError {
    /// 找不到指定房屋
    HouseNotFound {
        /// 房屋持久化 ID
        house_id: u64,
    },
    /// 無法建立或取得回收目標容器
    TargetContainerUnavailable {
        /// 房屋持久化 ID
        house_id: u64,
    },
    /// ECS 房屋實體移除失敗
    DespawnFailed {
        /// 房屋持久化 ID
        house_id: u64,
    },
}

impl fmt::Display for HouseRecoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HouseNotFound { house_id } => write!(f, "找不到房屋 {house_id}"),
            Self::TargetContainerUnavailable { house_id } => {
                write!(f, "房屋 {house_id} 的回收目標容器無法建立")
            }
            Self::DespawnFailed { house_id } => write!(f, "房屋 {house_id} 的 ECS 實體移除失敗"),
        }
    }
}

impl std::error::Error for HouseRecoveryError {}

/// 強制拆除指定房屋：先將屋內儲物箱與鎖定物件回收至屋主銀行箱或安全回收箱，
/// 再移除 ECS 房屋實體群並派發持久化刪除。
///
/// 整個流程為「先回收、後移除」：任何回收目標建立失敗都會在動到房屋實體前中止，
/// 避免留下無主物件或懸空實體。
pub fn force_demolish_house(
    world: &mut World,
    house_id: u64,
    refund_to_bank: bool,
) -> Result<HouseDemolitionSummary, HouseRecoveryError> {
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<HouseBlockers>();

    let house_entity = world
        .get_resource::<HouseRegistry>()
        .and_then(|registry| registry.get_house_entity(house_id))
        .ok_or(HouseRecoveryError::HouseNotFound { house_id })?;

    let (owner_serial, half_width, half_length, map_id, x, y, z, removed_entities) = {
        let entity = world
            .get_entity(house_entity)
            .map_err(|_| HouseRecoveryError::HouseNotFound { house_id })?;
        let house = entity
            .get::<HouseComponent>()
            .ok_or(HouseRecoveryError::HouseNotFound { house_id })?;
        let transform = entity
            .get::<Transform>()
            .ok_or(HouseRecoveryError::HouseNotFound { house_id })?;
        (
            house.owner_serial,
            house.half_width,
            house.half_length,
            transform.map_id,
            transform.position.x.round() as i32,
            transform.position.y.round() as i32,
            transform
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
            house.entities.len().max(1),
        )
    };

    let (lockdown_serials, secure_serials) = world
        .get::<HouseItemLockComponent>(house_entity)
        .map(|locks| {
            (
                locks
                    .lockdowns
                    .iter()
                    .map(|record| record.serial)
                    .collect::<Vec<_>>(),
                locks
                    .secures
                    .iter()
                    .map(|record| record.serial)
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap_or_default();

    let mut roots: Vec<Entity> = Vec::new();

    // 1. 明確登記的 Lockdown 物品與 Secure 容器
    if let Some(mapping) = world.get_resource::<EntityMappingManager>() {
        for serial in lockdown_serials.iter().chain(secure_serials.iter()) {
            if let Some(entity) = mapping.get_entity(*serial)
                && world.get::<Item>(entity).is_some()
            {
                roots.push(entity);
            }
        }
    }

    // 2. 佔地範圍內的可回收地面物品（不含房屋結構實體）
    if let Some(mut query) = world.try_query::<(Entity, &Item, &Transform, Option<&ItemLocation>)>()
    {
        for (entity, _item, transform, location) in query.iter(world) {
            if entity == house_entity || world.get::<HousePartComponent>(entity).is_some() {
                continue;
            }
            if !matches!(location, None | Some(ItemLocation::Ground)) {
                continue;
            }
            if transform.map_id != map_id {
                continue;
            }
            let tile_x = transform.position.x.round() as i32;
            let tile_y = transform.position.y.round() as i32;
            let inside = if let Some(blockers) = world.get_resource::<HouseBlockers>() {
                blockers.house_at(tile_x, tile_y, map_id) == Some(house_id)
            } else {
                (tile_x - x).abs() <= half_width && (tile_y - y).abs() <= half_length
            };
            if inside {
                roots.push(entity);
            }
        }
    }

    // 3. 去除重複，並排除已包含在其他回收容器內的子物件
    let root_set: HashSet<Entity> = roots.into_iter().collect();
    let mut nested = HashSet::new();
    for root in &root_set {
        collect_container_descendants(world, *root, &mut nested);
    }
    let mut roots: Vec<Entity> = root_set
        .into_iter()
        .filter(|entity| !nested.contains(entity))
        .collect();
    roots.sort_by_key(|entity| entity.to_bits());

    let owner_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(owner_serial));

    let bank_target = if refund_to_bank {
        owner_entity.and_then(|owner| {
            ensure_bank_box_container(world, owner, owner_serial)
                .map(|(container, serial)| (container, serial, owner))
        })
    } else {
        None
    };

    let (target_container, target_serial, refunded_to_bank, bank_owner) = match bank_target {
        Some((container, serial, owner)) => (Some(container), serial, true, Some(owner)),
        None if roots.is_empty() => (None, 0, false, None),
        None => {
            let (container, serial) = spawn_house_recovery_crate(world, house_id, map_id, x, y, z)
                .ok_or(HouseRecoveryError::TargetContainerUnavailable { house_id })?;
            (Some(container), serial, false, None)
        }
    };

    let Some(target_container) = target_container else {
        return Err(HouseRecoveryError::TargetContainerUnavailable { house_id });
    };

    for item in &roots {
        relocate_recovered_item(
            world,
            *item,
            target_container,
            refunded_to_bank,
            bank_owner,
            (map_id, x, y, z),
        );
    }
    recalculate_container_weight(world, target_container);

    let recovered_containers = roots
        .iter()
        .filter(|entity| world.get::<Container>(**entity).is_some())
        .count();

    if !despawn_house(world, house_id) {
        return Err(HouseRecoveryError::DespawnFailed { house_id });
    }

    Ok(HouseDemolitionSummary {
        house_id,
        owner_serial,
        removed_entities,
        recovered_items: roots.len(),
        recovered_containers,
        refunded_to_bank,
        target_container_serial: target_serial,
    })
}

fn collect_container_descendants(world: &World, root: Entity, descendants: &mut HashSet<Entity>) {
    let mut stack = vec![root];
    while let Some(entity) = stack.pop() {
        let Some(container) = world.get::<Container>(entity) else {
            continue;
        };
        for &child in &container.items {
            if child != root && descendants.insert(child) {
                stack.push(child);
            }
        }
    }
}

fn ensure_bank_box_container(
    world: &mut World,
    owner: Entity,
    owner_serial: u32,
) -> Option<(Entity, u32)> {
    if let Some(bank) = world.get::<BankBox>(owner).copied()
        && world.get::<Container>(bank.container).is_some()
    {
        return Some((bank.container, bank.serial));
    }

    let existing = {
        let mut query = world.query::<(Entity, &ItemLocation)>();
        query
            .iter(world)
            .find_map(|(entity, location)| match location {
                ItemLocation::Equipped {
                    owner: linked_owner,
                    layer: linked_layer,
                } if *linked_owner == owner && *linked_layer == layer::BANK_BOX => Some(entity),
                _ => None,
            })
    };
    if let Some(container) = existing {
        let serial = world
            .get::<NetworkSerial>(container)
            .map(|serial| serial.serial)
            .unwrap_or_else(|| bank_box_serial(owner_serial));
        world
            .entity_mut(owner)
            .insert(BankBox { container, serial });
        return Some((container, serial));
    }

    let expected_serial = bank_box_serial(owner_serial);
    let mapped = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(expected_serial));
    if let Some(container) = mapped
        && world.get::<Container>(container).is_some()
    {
        world.entity_mut(owner).insert(BankBox {
            container,
            serial: expected_serial,
        });
        return Some((container, expected_serial));
    }

    let container = world
        .spawn((
            Item {
                item_id: ITEM_ID_BANK_BOX,
                amount: 1,
                weight: 0,
                movable: false,
                name: "Bank Box".to_string(),
                ..Item::default()
            },
            Container {
                max_items: BANK_BOX_MAX_ITEMS,
                max_weight: BANK_BOX_MAX_WEIGHT,
                ..Container::default()
            },
            ItemLocation::Equipped {
                owner,
                layer: layer::BANK_BOX,
            },
        ))
        .id();
    let registered = world
        .get_resource_mut::<EntityMappingManager>()
        .is_some_and(|mut mapping| mapping.register_entity_with_serial(container, expected_serial));
    if !registered {
        world.despawn(container);
        return None;
    }
    world
        .entity_mut(container)
        .insert(NetworkSerial::persistent(expected_serial));
    world.entity_mut(owner).insert(BankBox {
        container,
        serial: expected_serial,
    });
    Some((container, expected_serial))
}

fn spawn_house_recovery_crate(
    world: &mut World,
    house_id: u64,
    map_id: u8,
    x: i32,
    y: i32,
    z: i8,
) -> Option<(Entity, u32)> {
    let container = world
        .spawn((
            Item {
                item_id: HOUSE_RECOVERY_CONTAINER_ITEM_ID,
                amount: 1,
                weight: 0,
                movable: false,
                name: format!("House {house_id} Recovery Crate"),
                ..Item::default()
            },
            Transform::new(Vec3::new(x as f32, y as f32, f32::from(z)), map_id, 0),
            Container {
                max_items: u16::MAX,
                max_weight: u16::MAX,
                ..Container::default()
            },
            ItemLocation::Ground,
        ))
        .id();
    let serial = world
        .get_resource_mut::<EntityMappingManager>()
        .map(|mut mapping| mapping.register_item(container))
        .unwrap_or(0);
    if serial == 0 {
        world.despawn(container);
        return None;
    }
    world
        .entity_mut(container)
        .insert(NetworkSerial::persistent(serial));
    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        spatial.grid_mut().insert(container, (x as f32, y as f32));
    }
    Some((container, serial))
}

fn relocate_recovered_item(
    world: &mut World,
    item: Entity,
    target_container: Entity,
    refunded_to_bank: bool,
    bank_owner: Option<Entity>,
    house_position: (u8, i32, i32, i8),
) {
    detach_from_all_containers(world, item);

    if let Some(lock) = world.get::<HouseLockdownComponent>(item).copied() {
        if let Some(mut item_component) = world.get_mut::<Item>(item) {
            item_component.movable = lock.original_movable;
        }
        world.entity_mut(item).remove::<HouseLockdownComponent>();
    }
    world.entity_mut(item).remove::<HouseSecureComponent>();

    if refunded_to_bank {
        if let Some(owner) = bank_owner {
            world
                .entity_mut(item)
                .insert(ItemLocation::BankBox { owner });
        }
    } else {
        world.entity_mut(item).insert(ItemLocation::Ground);
        let (map_id, x, y, z) = house_position;
        world.entity_mut(item).insert(Transform::new(
            Vec3::new(x as f32, y as f32, f32::from(z)),
            map_id,
            0,
        ));
    }

    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        spatial.grid_mut().remove(item);
    }

    if let Some(mut container) = world.get_mut::<Container>(target_container)
        && !container.items.contains(&item)
    {
        container.items.push(item);
    }
}

fn detach_from_all_containers(world: &mut World, item: Entity) {
    let containers: Vec<Entity> = {
        let mut query = world.query_filtered::<(Entity, &Container), With<Container>>();
        query
            .iter(world)
            .filter(|(_, container)| container.items.contains(&item))
            .map(|(entity, _)| entity)
            .collect()
    };

    for container_entity in containers {
        if let Some(mut container) = world.get_mut::<Container>(container_entity) {
            container.items.retain(|&child| child != item);
        }
        recalculate_container_weight(world, container_entity);
    }
}

fn recalculate_container_weight(world: &mut World, container_entity: Entity) {
    let items = world
        .get::<Container>(container_entity)
        .map(|container| container.items.clone())
        .unwrap_or_default();
    let total = items.iter().fold(0u16, |total, entity| {
        let weight = world.get::<Item>(*entity).map_or(0, |item| item.weight);
        total.saturating_add(weight)
    });
    if let Some(mut container) = world.get_mut::<Container>(container_entity) {
        container.current_weight = total;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{
        AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn,
    };
    use crate::core::region::{
        MapBounds, MapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
    };
    use glam::Vec3;

    const MAP_W: u16 = 64;
    const MAP_H: u16 = 64;
    const CENTER: i32 = 20;
    const SPEC_HALF: i32 = 6;

    fn grass_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z,
                flags: 0,
            },
            statics: Vec::new(),
        }
    }

    fn flat_memory(z: i8) -> MemoryTerrain {
        MemoryTerrain::new().with_flat_map(0, MAP_W, MAP_H, z)
    }

    fn registry_of(kind: RegionKind) -> RegionRegistry {
        let mut registry = RegionRegistry::new();
        let definition = RegionDefinition::new(
            RegionId::new("test").expect("測試區域 ID 應合法"),
            "Test",
            MapFacet::Felucca,
            kind,
            10,
            vec![MapBounds::new(0, 0, MAP_W - 1, MAP_H - 1).expect("測試邊界應合法")],
            RegionRules::default_for_kind(kind),
        )
        .expect("測試區域定義應合法");
        registry.register(definition).expect("測試區域註冊應成功");
        registry
    }

    fn build_world(mem: MemoryTerrain, registry: Option<RegionRegistry>) -> World {
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        if let Some(registry) = registry {
            world.insert_resource(RegionRegistryResource(registry));
        }
        world.insert_resource(HousePlacementConfig::default());
        world.insert_resource(HouseBlockers::default());
        world.insert_resource(DoorBlockers::default());
        world.init_resource::<EntityMappingManager>();
        world
    }

    fn spawn_player(world: &mut World, x: i32, y: i32) -> Entity {
        world
            .spawn((
                Player {
                    player_id: 1,
                    ..Player::default()
                },
                Transform {
                    position: Vec3::new(x as f32, y as f32, 0.0),
                    map_id: 0,
                    ..Transform::default()
                },
            ))
            .id()
    }

    fn spec() -> HouseMultiSpec {
        HouseMultiSpec::new(0x1234, SPEC_HALF, SPEC_HALF)
    }

    fn spawn_deed(world: &mut World, bound_owner: Option<u32>) -> Entity {
        world
            .spawn((
                Item {
                    item_id: 0x14F0,
                    amount: 1,
                    ..Item::default()
                },
                HouseDeedComponent {
                    spec: spec(),
                    bound_owner_serial: bound_owner,
                },
            ))
            .id()
    }

    fn validate(world: &World, ignore: &[Entity]) -> Result<i8, HousePlacementError> {
        let config = world
            .get_resource::<HousePlacementConfig>()
            .cloned()
            .unwrap_or_default();
        validate_house_placement(world, 0, CENTER, CENTER, &spec(), &config, ignore)
    }

    #[test]
    fn footprint_and_check_tiles_geometry() {
        let spec = HouseMultiSpec::new(0x1234, 6, 6);
        let footprint = spec.footprint_tiles(0, 0);
        assert_eq!(footprint.len(), 169);
        assert!(footprint.contains(&(0, 0)));
        assert!(footprint.contains(&(-6, -6)));
        assert!(footprint.contains(&(6, 6)));

        let buffered = spec.check_tiles(0, 0, 1);
        assert_eq!(buffered.len(), 225);
        assert!(buffered.contains(&(-7, -7)));
        assert!(buffered.contains(&(7, 7)));
        // 中心對稱
        for &(x, y) in &buffered {
            assert!(buffered.contains(&(-x, -y)), "格點 ({x},{y}) 缺少對稱點");
        }
        // buffer <= 0 等同佔地
        assert_eq!(spec.check_tiles(0, 0, 0).len(), 169);
        assert_eq!(spec.check_tiles(0, 0, -3), footprint);
    }

    #[test]
    fn rejects_without_region_registry() {
        let mut world = build_world(flat_memory(0), None);
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("缺少區域註冊表應拒絕建屋");
        assert!(matches!(
            err,
            HousePlacementError::NotInHousingRegion { .. }
        ));
    }

    #[test]
    fn rejects_guardzone_region() {
        let mut world = build_world(flat_memory(0), Some(registry_of(RegionKind::GuardZone)));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("守衛區應拒絕建屋");
        assert!(matches!(
            err,
            HousePlacementError::NotInHousingRegion { .. }
        ));
    }

    #[test]
    fn rejects_uneven_terrain() {
        let mem = flat_memory(0).with_tile(0, 21, 21, grass_col(3));
        let mut world = build_world(mem, Some(registry_of(RegionKind::HousingAllowed)));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("地形高低差過大應拒絕");
        assert!(matches!(
            err,
            HousePlacementError::NotFlatTerrain {
                z: 3,
                expected_z: 0,
                ..
            }
        ));
    }

    #[test]
    fn rejects_water_or_road_land_tile() {
        let water = TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z: 0,
                flags: tile_flags::WET,
            },
            statics: Vec::new(),
        };
        let road = TileColumn {
            land: LandTileSample {
                terrain_id: 0x0071,
                z: 0,
                flags: 0,
            },
            statics: Vec::new(),
        };

        let mem = flat_memory(0).with_tile(0, 18, 18, water);
        let mut world = build_world(mem, Some(registry_of(RegionKind::HousingAllowed)));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("水域地表應拒絕");
        assert!(matches!(
            err,
            HousePlacementError::BlockingLandTile {
                terrain_id: 0x00A8,
                ..
            }
        ));

        let mem = flat_memory(0).with_tile(0, 22, 22, road);
        let mut world = build_world(mem, Some(registry_of(RegionKind::HousingAllowed)));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("道路地表應拒絕");
        assert!(matches!(
            err,
            HousePlacementError::BlockingLandTile {
                terrain_id: 0x0071,
                ..
            }
        ));
    }

    #[test]
    fn rejects_impassable_static() {
        let blocked = TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0E3D,
                z: 0,
                height: 5,
                hue: 0,
                flags: tile_flags::IMPASSABLE,
            }],
        };
        let mem = flat_memory(0).with_tile(0, 19, 19, blocked);
        let mut world = build_world(mem, Some(registry_of(RegionKind::HousingAllowed)));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let err = validate(&world, &[player]).expect_err("不可通行靜態物件應拒絕");
        assert!(matches!(
            err,
            HousePlacementError::BlockingStatic {
                item_id: 0x0E3D,
                ..
            }
        ));
    }

    #[test]
    fn rejects_entity_obstruction_but_ignores_player_and_deed() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        let player = spawn_player(&mut world, CENTER, CENTER);
        let deed = spawn_deed(&mut world, None);

        // 玩家自身位於佔地中心，但在 ignore 名單中 → 通過
        assert!(validate(&world, &[player, deed]).is_ok());

        let obstacle = world
            .spawn((
                Item {
                    movable: false,
                    ..Item::default()
                },
                Transform {
                    position: Vec3::new(15.0, 15.0, 0.0),
                    map_id: 0,
                    ..Transform::default()
                },
            ))
            .id();

        let err = validate(&world, &[player, deed]).expect_err("不可移動物品應阻擋放置");
        assert!(matches!(
            err,
            HousePlacementError::FootprintObstructed { x: 15, y: 15 }
        ));

        // 將障礙物加入 ignore 後應重新通過
        assert!(validate(&world, &[player, deed, obstacle]).is_ok());
    }

    #[test]
    fn rejects_existing_house_blocker() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        let player = spawn_player(&mut world, CENTER, CENTER);
        let deed = spawn_deed(&mut world, None);
        world
            .resource_mut::<HouseBlockers>()
            .register_footprint(7, 0, &[(CENTER, CENTER)]);

        let err = validate(&world, &[player, deed]).expect_err("既有房屋佔地應拒絕重疊");
        assert!(matches!(
            err,
            HousePlacementError::OverlapsExistingHouse { house_id: 7, .. }
        ));

        // 拆除後應可重新放置
        world.resource_mut::<HouseBlockers>().unregister_house(7);
        assert!(validate(&world, &[player, deed]).is_ok());
    }

    #[test]
    fn accepts_open_flat_housing_region_and_preserves_deed() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        let player = spawn_player(&mut world, CENTER, CENTER);
        let deed = spawn_deed(&mut world, Some(1));
        let serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(deed);

        let preview = begin_house_placement(&mut world, player, deed).expect("合法空地應啟動預覽");
        assert!(preview.valid);
        assert!(preview.last_error.is_none());
        assert_eq!(preview.multi_id, spec().multi_id);

        let deed_amount = world
            .get_entity(deed)
            .expect("地契實體應存在")
            .get::<Item>()
            .expect("地契應具 Item 組件")
            .amount;
        assert_eq!(deed_amount, 1, "預覽不得消耗地契");

        let verified = confirm_house_placement(&mut world, player).expect("合法預覽應可確認");
        assert_eq!(verified.deed_serial, serial);
        assert_eq!(verified.z, 0);
        assert_eq!(verified.footprint.len(), 169);
        assert_eq!((verified.x, verified.y), (CENTER, CENTER));
    }

    #[test]
    fn update_then_confirm_flow_and_cancel() {
        let mut registry = RegionRegistry::new();
        let housing = RegionDefinition::new(
            RegionId::new("housing").expect("測試區域 ID 應合法"),
            "Housing",
            MapFacet::Felucca,
            RegionKind::HousingAllowed,
            10,
            vec![MapBounds::new(0, 0, MAP_W - 1, MAP_H - 1).expect("測試邊界應合法")],
            RegionRules::default_for_kind(RegionKind::HousingAllowed),
        )
        .expect("測試區域定義應合法");
        registry.register(housing).expect("測試區域註冊應成功");
        let guard = RegionDefinition::new(
            RegionId::new("guard").expect("測試區域 ID 應合法"),
            "Guard",
            MapFacet::Felucca,
            RegionKind::GuardZone,
            50,
            vec![MapBounds::new(40, 0, MAP_W - 1, MAP_H - 1).expect("測試邊界應合法")],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .expect("測試區域定義應合法");
        registry.register(guard).expect("測試區域註冊應成功");

        let mut world = build_world(flat_memory(0), Some(registry));
        let player = spawn_player(&mut world, CENTER, CENTER);
        let deed = spawn_deed(&mut world, None);
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(deed);

        let preview = begin_house_placement(&mut world, player, deed).expect("合法空地應啟動預覽");
        assert!(preview.valid);

        let updated =
            update_house_placement_preview(&mut world, player, 0, 50, 50).expect("應可更新預覽");
        assert!(!updated.valid);
        assert!(matches!(
            updated.last_error,
            Some(HousePlacementError::NotInHousingRegion { .. })
        ));

        let restored = update_house_placement_preview(&mut world, player, 0, CENTER, CENTER)
            .expect("應可移回");
        assert!(restored.valid);
        assert!(restored.last_error.is_none());

        assert!(cancel_house_placement(&mut world, player));
        assert!(!cancel_house_placement(&mut world, player));
        assert_eq!(
            confirm_house_placement(&mut world, player),
            Err(HousePlacementError::NoActivePreview)
        );
    }

    #[test]
    fn rejects_non_deed_and_bound_owner_mismatch() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        let player = spawn_player(&mut world, CENTER, CENTER);

        let plain_item = world
            .spawn(Item {
                item_id: 0x0F3F,
                amount: 1,
                ..Item::default()
            })
            .id();
        assert_eq!(
            begin_house_placement(&mut world, player, plain_item),
            Err(HousePlacementError::NotAHouseDeed)
        );

        let bound_deed = spawn_deed(&mut world, Some(999));
        assert_eq!(
            begin_house_placement(&mut world, player, bound_deed),
            Err(HousePlacementError::UnauthorizedActor)
        );
    }

    #[test]
    fn rejects_out_of_bounds_center() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        let player = spawn_player(&mut world, 2, CENTER);
        let config = world
            .get_resource::<HousePlacementConfig>()
            .cloned()
            .unwrap_or_default();
        let err = validate_house_placement(&world, 0, 2, CENTER, &spec(), &config, &[player])
            .expect_err("佔地越界應拒絕");
        assert!(matches!(err, HousePlacementError::OutOfBounds { x, .. } if x < 0));
    }

    #[test]
    fn house_containers_and_deed_keep_zero_durability() {
        let mut world = build_world(
            flat_memory(0),
            Some(registry_of(RegionKind::HousingAllowed)),
        );
        world.insert_resource(EntityMappingManager::default());

        let (crate_entity, _) =
            spawn_house_recovery_crate(&mut world, 42, 0, CENTER, CENTER, 0)
                .expect("應能生成房屋恢復箱");
        let mut crate_item = world
            .get_mut::<Item>(crate_entity)
            .expect("恢復箱應有 Item 元件");
        crate::core::item_network::apply_item_defaults(&mut crate_item);
        assert_eq!((crate_item.durability, crate_item.max_durability), (0, 0));

        let deed = spawn_deed(&mut world, None);
        let mut deed_item = world.get_mut::<Item>(deed).expect("契約應有 Item 元件");
        crate::core::item_network::apply_item_defaults(&mut deed_item);
        assert_eq!((deed_item.durability, deed_item.max_durability), (0, 0));
    }
}
