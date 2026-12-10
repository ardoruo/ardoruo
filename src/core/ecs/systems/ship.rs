//! 船隻系統（`T-04-05`）：Multi 生成、水域檢查、空間阻擋與持久化重建
//!
//! 實作船隻地契於世界座標放置之水域檢查、船體與附屬組件（左右舷梯、舵手 Tillerman）
//! 生成、空間索引／阻擋同步，以及重啟後自 SQLite 完整重建船隻實體群。
//! 並預留 `T-04-06`（舵手航向控制）與 `T-04-08`（舷梯開關與登離船）之擴充介面。
//!
//! `[待確認規格]`：船型 Multi ID、佔地尺寸、航行緩衝格數、淺灘排除規則與組件偏移座標
//! 目前採可設定參數與 ServUO/ClassicUO 基準預設值，後續可依 `.rpx`/Multi 定義檔調整。

use std::collections::{HashMap, HashSet};

use bevy_ecs::prelude::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::core::asset_manager::{SharedAssetManager, TileColumn, tile_flags};
use crate::core::ecs::components::{Item, Mobile, Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::harvest::is_water_tile;
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, is_within_aoi};
use crate::core::spatial::system::SpatialIndex;
use crate::network::codec::UoPacket;
use crate::persistence::{
    PlankSide, ShipComponentKind, ShipComponentRecord, ShipFacing, ShipRecord, ShipSpeed, ShipType,
    SnapshotPersistenceHandle,
};

/// 單一船型之 Multi 尺寸與組件偏移規格（基準朝向 `ShipFacing::North`）
///
/// `[待確認規格]`：各船型實際 `half_width`、`half_length`、`item_id` 與附屬組件偏移量
/// 需依目標客戶端 `multi.mul` / `.rpx` 定義對齊。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipMultiSpec {
    pub ship_type: ShipType,
    /// 船體寬度半徑（X 軸向左右各延伸格數；總寬 = `2 * half_width + 1`）
    pub half_width: i32,
    /// 船體長度半徑（Y 軸向前後各延伸格數；總長 = `2 * half_length + 1`）
    pub half_length: i32,
    /// 船體 Multi 物品 ID 基準值（會依朝向與 `ShipType::default_multi_id` 對應）
    pub hull_item_id: u16,
    /// 左舷梯相對偏移 `(dx, dy, dz)`（North 基準）
    pub left_plank_offset: (i32, i32, i8),
    /// 右舷梯相對偏移 `(dx, dy, dz)`（North 基準）
    pub right_plank_offset: (i32, i32, i8),
    /// 舵手（Tillerman）相對偏移 `(dx, dy, dz)`（North 基準）
    pub tillerman_offset: (i32, i32, i8),
    /// 左舷梯預設物品 ID（`[待確認規格]`）
    pub left_plank_item_id: u16,
    /// 右舷梯預設物品 ID（`[待確認規格]`）
    pub right_plank_item_id: u16,
    /// 舵手（Tillerman）預設物品 ID（`[待確認規格]`）
    pub tillerman_item_id: u16,
}

impl ShipMultiSpec {
    /// 依船型取得預設 Multi 規格（`[待確認規格]`）
    #[must_use]
    pub const fn default_for(ship_type: ShipType) -> Self {
        match ship_type {
            ShipType::Small | ShipType::SmallDragon => Self {
                ship_type,
                half_width: 2,
                half_length: 4,
                hull_item_id: 0x4000,
                left_plank_offset: (-2, 0, 0),
                right_plank_offset: (2, 0, 0),
                tillerman_offset: (0, -4, 0),
                left_plank_item_id: 0x3EB1,
                right_plank_item_id: 0x3EB2,
                tillerman_item_id: 0x3E4E,
            },
            ShipType::Medium | ShipType::MediumDragon => Self {
                ship_type,
                half_width: 2,
                half_length: 5,
                hull_item_id: 0x4008,
                left_plank_offset: (-2, 0, 0),
                right_plank_offset: (2, 0, 0),
                tillerman_offset: (0, -5, 0),
                left_plank_item_id: 0x3EB1,
                right_plank_item_id: 0x3EB2,
                tillerman_item_id: 0x3E4E,
            },
            ShipType::Large | ShipType::LargeDragon => Self {
                ship_type,
                half_width: 2,
                half_length: 6,
                hull_item_id: 0x4010,
                left_plank_offset: (-2, -1, 0),
                right_plank_offset: (2, -1, 0),
                tillerman_offset: (0, -6, 0),
                left_plank_item_id: 0x3EB1,
                right_plank_item_id: 0x3EB2,
                tillerman_item_id: 0x3E4E,
            },
        }
    }

    /// 計算指定朝向下船體佔地之所有世界座標 `(x, y)`
    #[must_use]
    pub fn footprint_tiles(
        &self,
        center_x: i32,
        center_y: i32,
        facing: ShipFacing,
    ) -> Vec<(i32, i32)> {
        let mut tiles = Vec::new();
        for dx in -self.half_width..=self.half_width {
            for dy in -self.half_length..=self.half_length {
                let (rx, ry) = facing.rotate_offset(dx, dy);
                tiles.push((center_x + rx, center_y + ry));
            }
        }
        tiles
    }

    /// 計算含航行緩衝範圍之水域檢查格點 `(x, y)`
    #[must_use]
    pub fn navigation_check_tiles(
        &self,
        center_x: i32,
        center_y: i32,
        facing: ShipFacing,
        buffer_tiles: i32,
    ) -> Vec<(i32, i32)> {
        let buf = buffer_tiles.max(0);
        let mut tiles = Vec::new();
        for dx in -(self.half_width + buf)..=(self.half_width + buf) {
            for dy in -(self.half_length + buf)..=(self.half_length + buf) {
                let (rx, ry) = facing.rotate_offset(dx, dy);
                tiles.push((center_x + rx, center_y + ry));
            }
        }
        tiles
    }
}

/// 船隻放置與水域檢查可設定參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipPlacementConfig {
    /// 船體外圍額外航行緩衝格數（`[待確認規格]`，預設 1 格）
    pub nav_buffer_tiles: i32,
    /// 是否排除帶有 `SURFACE`/`BRIDGE`/`WALL` 或非水域 `IMPASSABLE` 靜態物件之淺灘／障礙格
    pub reject_shallow_or_surface_statics: bool,
    /// 成功放置時是否消耗地契（預設 `true`）
    pub consume_deed_on_success: bool,
    /// 各船型客製化 Multi 規格覆寫表（未指定則使用 `ShipMultiSpec::default_for`）
    pub custom_specs: HashMap<ShipType, ShipMultiSpec>,
}

impl Default for ShipPlacementConfig {
    fn default() -> Self {
        Self {
            nav_buffer_tiles: 1,
            reject_shallow_or_surface_statics: true,
            consume_deed_on_success: true,
            custom_specs: HashMap::new(),
        }
    }
}

impl ShipPlacementConfig {
    /// 取得指定船型生效的 Multi 規格
    #[must_use]
    pub fn spec_for(&self, ship_type: ShipType) -> ShipMultiSpec {
        self.custom_specs
            .get(&ship_type)
            .cloned()
            .unwrap_or_else(|| ShipMultiSpec::default_for(ship_type))
    }
}

/// 船隻地契組件（附掛於地契物品實體）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipDeedComponent {
    pub ship_type: ShipType,
    pub preferred_facing: ShipFacing,
    /// 若為 `Some(serial)`，僅允許指定擁有者放置；`None` 表示任何合法持有者可放置
    pub bound_owner_serial: Option<u32>,
}

/// 船體主組件（附掛於 Multi 主實體）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipComponent {
    pub ship_id: u64,
    pub ship_type: ShipType,
    pub multi_id: u16,
    pub facing: ShipFacing,
    pub owner_serial: u32,
    pub owner_account_id: Option<String>,
    pub co_owners: Vec<u32>,
    /// 預留 `T-04-06`：是否下錨固定
    pub anchored: bool,
    /// 預留 `T-04-06`：目前航行速度檔位
    pub speed: ShipSpeed,
    /// 預留 `T-04-06`：目標航向
    pub target_heading: ShipFacing,
    /// 對應左右舷梯與舵手實體
    #[serde(skip)]
    pub left_plank: Option<Entity>,
    #[serde(skip)]
    pub right_plank: Option<Entity>,
    #[serde(skip)]
    pub tillerman: Option<Entity>,
}

/// 船隻舷梯組件（預留 `T-04-08` 舷梯開關、上鎖與登離船介面）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipPlankComponent {
    pub ship_id: u64,
    pub side: PlankSide,
    /// 相對船體中心之位移（`ShipFacing::North` 基準）
    pub offset: (i32, i32, i8),
    pub is_open: bool,
    pub locked: bool,
    pub key_id: u16,
}

/// 舵手（Tillerman）組件（預留 `T-04-06` 指令解析與互動介面）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TillermanComponent {
    pub ship_id: u64,
    /// 相對船體中心之位移（`ShipFacing::North` 基準）
    pub offset: (i32, i32, i8),
    pub title: String,
}

/// 船隻全域註冊表資源
#[derive(Resource, Debug, Default)]
pub struct ShipRegistry {
    ships: HashMap<u64, Entity>,
    hull_serial_to_id: HashMap<u32, u64>,
    component_to_ship: HashMap<Entity, u64>,
    next_ship_id: u64,
}

impl ShipRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            ships: HashMap::new(),
            hull_serial_to_id: HashMap::new(),
            component_to_ship: HashMap::new(),
            next_ship_id: 1,
        }
    }

    fn allocate_ship_id(&mut self) -> u64 {
        let id = self.next_ship_id.max(1);
        self.next_ship_id = id.saturating_add(1);
        id
    }

    fn ensure_next_id_above(&mut self, ship_id: u64) {
        if self.next_ship_id <= ship_id {
            self.next_ship_id = ship_id.saturating_add(1);
        }
    }

    #[must_use]
    pub fn get_ship_entity(&self, ship_id: u64) -> Option<Entity> {
        self.ships.get(&ship_id).copied()
    }

    #[must_use]
    pub fn get_ship_by_hull_serial(&self, serial: u32) -> Option<u64> {
        self.hull_serial_to_id.get(&serial).copied()
    }

    #[must_use]
    pub fn get_ship_for_component(&self, entity: Entity) -> Option<u64> {
        self.component_to_ship.get(&entity).copied()
    }

    /// 取得船隻 ID 對應實體之迭代器
    pub fn iter(&self) -> impl Iterator<Item = (&u64, &Entity)> {
        self.ships.iter()
    }

    #[must_use]
    pub fn ship_count(&self) -> usize {
        self.ships.len()
    }
}

/// 船隻空間阻擋索引（記錄每艘船體目前佔用之世界座標 `(x, y, map_id) -> ship_id`）
#[derive(Resource, Debug, Default)]
pub struct ShipBlockers {
    occupied: HashMap<(i32, i32, u8), u64>,
}

impl ShipBlockers {
    /// 查詢指定格點是否被船隻佔據阻擋
    #[must_use]
    pub fn is_blocked(&self, x: i32, y: i32, map_id: u8) -> bool {
        self.occupied.contains_key(&(x, y, map_id))
    }

    /// 查詢指定格點所屬船隻 ID
    #[must_use]
    pub fn ship_at(&self, x: i32, y: i32, map_id: u8) -> Option<u64> {
        self.occupied.get(&(x, y, map_id)).copied()
    }

    pub(crate) fn register_footprint(&mut self, ship_id: u64, map_id: u8, tiles: &[(i32, i32)]) {
        for &(x, y) in tiles {
            self.occupied.insert((x, y, map_id), ship_id);
        }
    }

    pub(crate) fn unregister_ship(&mut self, ship_id: u64) {
        self.occupied.retain(|_, id| *id != ship_id);
    }
}

/// 船隻背景持久化資源包裝（供 ECS 內非阻塞派發 SQLite 寫入）
#[derive(Resource, Clone, Debug)]
pub struct ShipPersistenceResource(pub SnapshotPersistenceHandle);

/// 船隻地契放置請求
#[derive(Debug, Clone)]
pub struct ShipPlacementRequest {
    pub deed_entity: Entity,
    pub actor_serial: u32,
    pub actor_account_id: Option<String>,
    pub map_id: u8,
    pub target_x: i32,
    pub target_y: i32,
    pub facing: Option<ShipFacing>,
    pub ship_name: Option<String>,
}

/// 船隻生成／重建結果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnedShip {
    pub ship_id: u64,
    pub hull_entity: Entity,
    pub hull_serial: u32,
    pub left_plank_entity: Entity,
    pub right_plank_entity: Entity,
    pub tillerman_entity: Entity,
    pub footprint_count: usize,
}

/// 船隻放置與水域檢查錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShipPlacementError {
    InvalidDeedEntity,
    NotAShipDeed,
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
    LandOrNonWater {
        map_id: u8,
        x: i32,
        y: i32,
    },
    ShallowOrBlocked {
        map_id: u8,
        x: i32,
        y: i32,
    },
    OverlapsExistingShip {
        x: i32,
        y: i32,
        existing_ship_id: u64,
    },
    DuplicateShipId {
        ship_id: u64,
    },
    SerialConflict {
        serial: u32,
    },
}

/// 船隻控制／舷梯操作錯誤（預留 `T-04-06` / `T-04-08`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShipControlError {
    ShipNotFound { ship_id: u64 },
    PlankNotFound,
    Unauthorized,
    ShipAnchored,
}

/// 判定單一格點是否為「可航行深水」（`[待確認規格]`）
///
/// - 必須符合 [`is_water_tile`]（地表或靜態具 `WET` 旗標或標準水域 ID）。
/// - 若開啟 `reject_shallow_or_surface_statics`，排除含有陸地表面／橋樑／牆體（`SURFACE | BRIDGE | WALL`）
///   或非水域 `IMPASSABLE` 障礙靜態物件（如礁岩、淺灘木樁、碼頭）之格點。
#[must_use]
pub fn is_navigable_water_tile(column: &TileColumn, config: &ShipPlacementConfig) -> bool {
    if !is_water_tile(column) {
        return false;
    }
    if !config.reject_shallow_or_surface_statics {
        return true;
    }

    // 若地表本身不可行走且非 WET（例如海岸交界），視同淺灘／陸地排除
    let land_is_water = (column.land.flags & tile_flags::WET) != 0
        || matches!(column.land.terrain_id, 0x00A8..=0x00AB | 0x0136..=0x0137);
    let has_blocking_static = column.statics.iter().any(|s| {
        let is_water_static = (s.flags & tile_flags::WET) != 0
            || matches!(s.item_id, 0x1796..=0x17B2 | 0x346E..=0x3530);
        let has_solid_surface =
            (s.flags & (tile_flags::SURFACE | tile_flags::BRIDGE | tile_flags::WALL)) != 0;
        let has_non_water_impassable = (s.flags & tile_flags::IMPASSABLE) != 0 && !is_water_static;
        has_solid_surface || has_non_water_impassable
    });

    if has_blocking_static {
        return false;
    }

    land_is_water
        || column.statics.iter().any(|s| {
            (s.flags & tile_flags::WET) != 0
                || matches!(s.item_id, 0x1796..=0x17B2 | 0x346E..=0x3530)
        })
}

/// 檢核目標船隻佔地與航行緩衝範圍內是否全為合法可航行水域
pub fn validate_ship_water_area(
    world: &World,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    spec: &ShipMultiSpec,
    facing: ShipFacing,
    config: &ShipPlacementConfig,
) -> Result<i8, ShipPlacementError> {
    let Some(assets) = world.get_resource::<SharedAssetManager>() else {
        return Err(ShipPlacementError::NoTerrainData { map_id });
    };
    let Some((width, height)) = assets.0.terrain_map_dimensions(map_id) else {
        return Err(ShipPlacementError::NoTerrainData { map_id });
    };

    let check_tiles =
        spec.navigation_check_tiles(center_x, center_y, facing, config.nav_buffer_tiles);
    let door_blockers = world.get_resource::<DoorBlockers>();
    let ship_blockers = world.get_resource::<ShipBlockers>();

    let mut center_z: Option<i8> = None;

    for (x, y) in check_tiles {
        if x < 0 || y < 0 || x >= i32::from(width) || y >= i32::from(height) {
            return Err(ShipPlacementError::OutOfBounds { map_id, x, y });
        }
        if let Some(existing_ship_id) = ship_blockers.and_then(|sb| sb.ship_at(x, y, map_id)) {
            return Err(ShipPlacementError::OverlapsExistingShip {
                x,
                y,
                existing_ship_id,
            });
        }
        if door_blockers.is_some_and(|db| db.is_blocked(x, y, map_id)) {
            return Err(ShipPlacementError::ShallowOrBlocked { map_id, x, y });
        }

        let Some(column) = assets.0.query_tile(map_id, x, y) else {
            return Err(ShipPlacementError::OutOfBounds { map_id, x, y });
        };

        if !is_water_tile(&column) {
            return Err(ShipPlacementError::LandOrNonWater { map_id, x, y });
        }
        if !is_navigable_water_tile(&column, config) {
            return Err(ShipPlacementError::ShallowOrBlocked { map_id, x, y });
        }

        if x == center_x && y == center_y {
            center_z = Some(column.land.z);
        }
    }

    Ok(center_z.unwrap_or(0))
}

/// 處理船隻地契於世界座標放置請求
///
/// - 驗證地契實體、持有權限與水域合法性；任一條件不符皆安全拒絕並保留地契。
/// - 驗證通過後生成船體、左右舷梯與舵手 Tillerman，更新空間索引、阻擋表與持久化。
pub fn place_ship_from_deed(
    world: &mut World,
    req: ShipPlacementRequest,
) -> Result<SpawnedShip, ShipPlacementError> {
    let Ok(deed_ref) = world.get_entity(req.deed_entity) else {
        return Err(ShipPlacementError::InvalidDeedEntity);
    };
    let Some(deed) = deed_ref.get::<ShipDeedComponent>().cloned() else {
        return Err(ShipPlacementError::NotAShipDeed);
    };
    let Some(deed_item) = deed_ref.get::<Item>().cloned() else {
        return Err(ShipPlacementError::NotAShipDeed);
    };
    if deed_item.amount == 0 {
        return Err(ShipPlacementError::DeedEmpty);
    }
    if let Some(bound_owner) = deed.bound_owner_serial
        && bound_owner != req.actor_serial
    {
        return Err(ShipPlacementError::UnauthorizedActor);
    }

    let config = world
        .get_resource::<ShipPlacementConfig>()
        .cloned()
        .unwrap_or_default();
    let spec = config.spec_for(deed.ship_type);
    let facing = req.facing.unwrap_or(deed.preferred_facing);

    // 1. 先行完整水域檢核；失敗立即返回並保留地契
    let water_z = validate_ship_water_area(
        world,
        req.map_id,
        req.target_x,
        req.target_y,
        &spec,
        facing,
        &config,
    )?;

    // 2. 分配 ship_id 與建立實體群
    world.init_resource::<ShipRegistry>();
    world.init_resource::<ShipBlockers>();
    world.init_resource::<EntityMappingManager>();

    let ship_id = world.resource_mut::<ShipRegistry>().allocate_ship_id();
    let ship_name = req
        .ship_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| deed.ship_type.display_name().to_string());
    let multi_id = deed.ship_type.default_multi_id(facing);

    let key_id = (ship_id & 0xFFFF) as u16;
    let record = ShipRecord {
        ship_id,
        hull_serial: 0, // 由 spawn_ship_entities 依 EntityMappingManager 分配
        ship_type: deed.ship_type,
        multi_id,
        facing,
        map_id: req.map_id,
        x: req.target_x,
        y: req.target_y,
        z: water_z,
        owner_serial: req.actor_serial,
        owner_account_id: req.actor_account_id.clone(),
        co_owners: Vec::new(),
        name: ship_name,
        anchored: true,
        speed: ShipSpeed::Stop,
        target_heading: facing,
        components: vec![
            ShipComponentRecord {
                serial: 0,
                kind: ShipComponentKind::LeftPlank,
                item_id: spec.left_plank_item_id,
                offset_x: spec.left_plank_offset.0,
                offset_y: spec.left_plank_offset.1,
                offset_z: spec.left_plank_offset.2,
                locked: true,
                is_open: false,
                key_id,
                name: "Left Plank".to_string(),
            },
            ShipComponentRecord {
                serial: 0,
                kind: ShipComponentKind::RightPlank,
                item_id: spec.right_plank_item_id,
                offset_x: spec.right_plank_offset.0,
                offset_y: spec.right_plank_offset.1,
                offset_z: spec.right_plank_offset.2,
                locked: true,
                is_open: false,
                key_id,
                name: "Right Plank".to_string(),
            },
            ShipComponentRecord {
                serial: 0,
                kind: ShipComponentKind::Tillerman,
                item_id: spec.tillerman_item_id,
                offset_x: spec.tillerman_offset.0,
                offset_y: spec.tillerman_offset.1,
                offset_z: spec.tillerman_offset.2,
                locked: false,
                is_open: false,
                key_id: 0,
                name: "Tillerman".to_string(),
            },
        ],
    };

    let spawned = spawn_ship_entities(world, &record, &spec, false)?;

    // 3. 消耗地契（僅於生成成功後執行）
    if config.consume_deed_on_success {
        consume_deed_entity(world, req.deed_entity);
    }

    // 4. 若掛載背景持久化管線，寫入 SQLite
    if let Some(persisted_record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &persisted_record);
    }

    info!(
        "⛵ 船隻生成完成: ship_id={}, type={:?}, pos=({}, {}, {}), map={}, owner=0x{:08X}",
        ship_id, deed.ship_type, req.target_x, req.target_y, water_z, req.map_id, req.actor_serial
    );

    Ok(spawned)
}

/// 伺服器重啟後自持久化紀錄完整重建船隻與附屬組件
pub fn restore_ships_from_records(
    world: &mut World,
    records: &[ShipRecord],
) -> Result<Vec<SpawnedShip>, ShipPlacementError> {
    world.init_resource::<ShipRegistry>();
    world.init_resource::<ShipBlockers>();
    world.init_resource::<EntityMappingManager>();

    let config = world
        .get_resource::<ShipPlacementConfig>()
        .cloned()
        .unwrap_or_default();

    let mut restored = Vec::with_capacity(records.len());
    for record in records {
        let spec = config.spec_for(record.ship_type);
        let spawned = spawn_ship_entities(world, record, &spec, true)?;
        restored.push(spawned);
    }

    info!("⛵ 已自持久化恢復 {} 艘船隻及其附屬組件", restored.len());
    Ok(restored)
}

/// 依 `ShipRecord` 於 ECS 世界生成船體、左右舷梯與舵手並更新索引
fn spawn_ship_entities(
    world: &mut World,
    record: &ShipRecord,
    spec: &ShipMultiSpec,
    preserve_serials: bool,
) -> Result<SpawnedShip, ShipPlacementError> {
    if world
        .resource::<ShipRegistry>()
        .ships
        .contains_key(&record.ship_id)
    {
        return Err(ShipPlacementError::DuplicateShipId {
            ship_id: record.ship_id,
        });
    }

    let left_spec = record
        .components
        .iter()
        .find(|c| c.kind == ShipComponentKind::LeftPlank)
        .cloned()
        .unwrap_or_else(|| ShipComponentRecord {
            serial: 0,
            kind: ShipComponentKind::LeftPlank,
            item_id: spec.left_plank_item_id,
            offset_x: spec.left_plank_offset.0,
            offset_y: spec.left_plank_offset.1,
            offset_z: spec.left_plank_offset.2,
            locked: true,
            is_open: false,
            key_id: (record.ship_id & 0xFFFF) as u16,
            name: "Left Plank".to_string(),
        });

    let right_spec = record
        .components
        .iter()
        .find(|c| c.kind == ShipComponentKind::RightPlank)
        .cloned()
        .unwrap_or_else(|| ShipComponentRecord {
            serial: 0,
            kind: ShipComponentKind::RightPlank,
            item_id: spec.right_plank_item_id,
            offset_x: spec.right_plank_offset.0,
            offset_y: spec.right_plank_offset.1,
            offset_z: spec.right_plank_offset.2,
            locked: true,
            is_open: false,
            key_id: (record.ship_id & 0xFFFF) as u16,
            name: "Right Plank".to_string(),
        });

    let tillerman_spec = record
        .components
        .iter()
        .find(|c| c.kind == ShipComponentKind::Tillerman)
        .cloned()
        .unwrap_or_else(|| ShipComponentRecord {
            serial: 0,
            kind: ShipComponentKind::Tillerman,
            item_id: spec.tillerman_item_id,
            offset_x: spec.tillerman_offset.0,
            offset_y: spec.tillerman_offset.1,
            offset_z: spec.tillerman_offset.2,
            locked: false,
            is_open: false,
            key_id: 0,
            name: "Tillerman".to_string(),
        });

    if preserve_serials {
        let mapping = world.resource::<EntityMappingManager>();
        let mut seen = HashSet::new();
        for serial in [
            record.hull_serial,
            left_spec.serial,
            right_spec.serial,
            tillerman_spec.serial,
        ] {
            if serial != 0 && (!seen.insert(serial) || mapping.has_serial(serial)) {
                return Err(ShipPlacementError::SerialConflict { serial });
            }
        }
    }

    // 生成船體
    let hull_entity = world
        .spawn((
            Item {
                item_id: record.multi_id,
                name: record.name.clone(),
                movable: false,
                ..Item::default()
            },
            Transform::new(
                Vec3::new(record.x as f32, record.y as f32, f32::from(record.z)),
                record.map_id,
                record.facing.as_u8(),
            ),
            ShipComponent {
                ship_id: record.ship_id,
                ship_type: record.ship_type,
                multi_id: record.multi_id,
                facing: record.facing,
                owner_serial: record.owner_serial,
                owner_account_id: record.owner_account_id.clone(),
                co_owners: record.co_owners.clone(),
                anchored: record.anchored,
                speed: record.speed,
                target_heading: record.target_heading,
                left_plank: None,
                right_plank: None,
                tillerman: None,
            },
        ))
        .id();

    let left_plank_entity = spawn_plank_entity(world, record, &left_spec, PlankSide::Left);
    let right_plank_entity = spawn_plank_entity(world, record, &right_spec, PlankSide::Right);
    let tillerman_entity = spawn_tillerman_entity(world, record, &tillerman_spec);

    // 補回船體對附屬組件實體的關聯
    if let Some(mut ship_comp) = world.get_mut::<ShipComponent>(hull_entity) {
        ship_comp.left_plank = Some(left_plank_entity);
        ship_comp.right_plank = Some(right_plank_entity);
        ship_comp.tillerman = Some(tillerman_entity);
    }

    // 註冊 NetworkSerial 至 EntityMappingManager
    let hull_serial = register_entity_serial(
        world,
        hull_entity,
        preserve_serials.then_some(record.hull_serial),
    );
    let _left_serial = register_entity_serial(
        world,
        left_plank_entity,
        preserve_serials.then_some(left_spec.serial),
    );
    let _right_serial = register_entity_serial(
        world,
        right_plank_entity,
        preserve_serials.then_some(right_spec.serial),
    );
    let _tillerman_serial = register_entity_serial(
        world,
        tillerman_entity,
        preserve_serials.then_some(tillerman_spec.serial),
    );

    // 註冊至 SpatialIndex（若存在）
    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        let mut grid = spatial.grid_mut();
        for entity in [
            hull_entity,
            left_plank_entity,
            right_plank_entity,
            tillerman_entity,
        ] {
            if let Some(tf) = world.get::<Transform>(entity) {
                grid.insert(entity, tf.position_2d());
            }
        }
    }

    // 註冊至 ShipRegistry 與 ShipBlockers
    {
        let mut registry = world.resource_mut::<ShipRegistry>();
        registry.ensure_next_id_above(record.ship_id);
        registry.ships.insert(record.ship_id, hull_entity);
        registry
            .hull_serial_to_id
            .insert(hull_serial, record.ship_id);
        registry
            .component_to_ship
            .insert(hull_entity, record.ship_id);
        registry
            .component_to_ship
            .insert(left_plank_entity, record.ship_id);
        registry
            .component_to_ship
            .insert(right_plank_entity, record.ship_id);
        registry
            .component_to_ship
            .insert(tillerman_entity, record.ship_id);
    }

    let footprint = spec.footprint_tiles(record.x, record.y, record.facing);
    let footprint_count = footprint.len();
    world.resource_mut::<ShipBlockers>().register_footprint(
        record.ship_id,
        record.map_id,
        &footprint,
    );

    Ok(SpawnedShip {
        ship_id: record.ship_id,
        hull_entity,
        hull_serial,
        left_plank_entity,
        right_plank_entity,
        tillerman_entity,
        footprint_count,
    })
}

fn spawn_plank_entity(
    world: &mut World,
    ship: &ShipRecord,
    comp: &ShipComponentRecord,
    side: PlankSide,
) -> Entity {
    let (rx, ry) = ship.facing.rotate_offset(comp.offset_x, comp.offset_y);
    let wx = ship.x + rx;
    let wy = ship.y + ry;
    let wz = ship.z.saturating_add(comp.offset_z);

    world
        .spawn((
            Item {
                item_id: comp.item_id,
                name: comp.name.clone(),
                movable: false,
                ..Item::default()
            },
            Transform::new(
                Vec3::new(wx as f32, wy as f32, f32::from(wz)),
                ship.map_id,
                ship.facing.as_u8(),
            ),
            ShipPlankComponent {
                ship_id: ship.ship_id,
                side,
                offset: (comp.offset_x, comp.offset_y, comp.offset_z),
                is_open: comp.is_open,
                locked: comp.locked,
                key_id: comp.key_id,
            },
        ))
        .id()
}

fn spawn_tillerman_entity(
    world: &mut World,
    ship: &ShipRecord,
    comp: &ShipComponentRecord,
) -> Entity {
    let (rx, ry) = ship.facing.rotate_offset(comp.offset_x, comp.offset_y);
    let wx = ship.x + rx;
    let wy = ship.y + ry;
    let wz = ship.z.saturating_add(comp.offset_z);

    world
        .spawn((
            Item {
                item_id: comp.item_id,
                name: comp.name.clone(),
                movable: false,
                ..Item::default()
            },
            Transform::new(
                Vec3::new(wx as f32, wy as f32, f32::from(wz)),
                ship.map_id,
                ship.facing.as_u8(),
            ),
            TillermanComponent {
                ship_id: ship.ship_id,
                offset: (comp.offset_x, comp.offset_y, comp.offset_z),
                title: comp.name.clone(),
            },
        ))
        .id()
}

fn register_entity_serial(world: &mut World, entity: Entity, preferred_serial: Option<u32>) -> u32 {
    let serial = {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        // 舊存檔可能把物品序列號存在 Mobile 區間，沿用會讓客戶端誤判為 Mobile
        match preferred_serial.filter(|&s| (0x4000_0000..0x8000_0000).contains(&s)) {
            Some(s) if mapping.register_entity_with_serial(entity, s) => s,
            _ => mapping.register_item(entity),
        }
    };
    if let Ok(mut entity_mut) = world.get_entity_mut(entity) {
        entity_mut.insert(NetworkSerial::persistent(serial));
    }
    serial
}

fn consume_deed_entity(world: &mut World, deed_entity: Entity) {
    let should_despawn = if let Some(mut item) = world.get_mut::<Item>(deed_entity) {
        if item.amount > 1 {
            item.amount -= 1;
            false
        } else {
            true
        }
    } else {
        false
    };

    if should_despawn {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(deed_entity);
        }
        if let Some(spatial) = world.get_resource::<SpatialIndex>() {
            spatial.grid_mut().remove(deed_entity);
        }
        world.despawn(deed_entity);
    }
}

/// 自 ECS 世界擷取指定船隻的完整持久化快照 [`ShipRecord`]
#[must_use]
pub fn build_ship_record_from_world(world: &World, ship_id: u64) -> Option<ShipRecord> {
    let registry = world.get_resource::<ShipRegistry>()?;
    let hull_entity = registry.get_ship_entity(ship_id)?;
    let hull_ref = world.get_entity(hull_entity).ok()?;
    let ship_comp = hull_ref.get::<ShipComponent>()?;
    let hull_tf = hull_ref.get::<Transform>()?;
    let hull_item = hull_ref.get::<Item>()?;
    let hull_serial = hull_ref
        .get::<NetworkSerial>()
        .map(|s| s.serial)
        .unwrap_or(0);

    let mut components = Vec::new();
    for entity_opt in [ship_comp.left_plank, ship_comp.right_plank] {
        if let Some(plank_entity) = entity_opt
            && let Ok(plank_ref) = world.get_entity(plank_entity)
            && let (Some(plank), Some(item)) = (
                plank_ref.get::<ShipPlankComponent>(),
                plank_ref.get::<Item>(),
            )
        {
            let serial = plank_ref
                .get::<NetworkSerial>()
                .map(|s| s.serial)
                .unwrap_or(0);
            let kind = match plank.side {
                PlankSide::Left => ShipComponentKind::LeftPlank,
                PlankSide::Right => ShipComponentKind::RightPlank,
            };
            components.push(ShipComponentRecord {
                serial,
                kind,
                item_id: item.item_id,
                offset_x: plank.offset.0,
                offset_y: plank.offset.1,
                offset_z: plank.offset.2,
                locked: plank.locked,
                is_open: plank.is_open,
                key_id: plank.key_id,
                name: item.name.clone(),
            });
        }
    }

    if let Some(tillerman_entity) = ship_comp.tillerman
        && let Ok(t_ref) = world.get_entity(tillerman_entity)
        && let (Some(tillerman), Some(item)) =
            (t_ref.get::<TillermanComponent>(), t_ref.get::<Item>())
    {
        let serial = t_ref.get::<NetworkSerial>().map(|s| s.serial).unwrap_or(0);
        components.push(ShipComponentRecord {
            serial,
            kind: ShipComponentKind::Tillerman,
            item_id: item.item_id,
            offset_x: tillerman.offset.0,
            offset_y: tillerman.offset.1,
            offset_z: tillerman.offset.2,
            locked: false,
            is_open: false,
            key_id: 0,
            name: item.name.clone(),
        });
    }

    Some(ShipRecord {
        ship_id,
        hull_serial,
        ship_type: ship_comp.ship_type,
        multi_id: ship_comp.multi_id,
        facing: ship_comp.facing,
        map_id: hull_tf.map_id,
        x: hull_tf.position.x.round() as i32,
        y: hull_tf.position.y.round() as i32,
        z: hull_tf
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
        owner_serial: ship_comp.owner_serial,
        owner_account_id: ship_comp.owner_account_id.clone(),
        co_owners: ship_comp.co_owners.clone(),
        name: hull_item.name.clone(),
        anchored: ship_comp.anchored,
        speed: ship_comp.speed,
        target_heading: ship_comp.target_heading,
        components,
    })
}

pub(crate) fn dispatch_save_ship(world: &World, record: &ShipRecord) {
    let handle = world
        .get_resource::<ShipPersistenceResource>()
        .map(|r| &r.0)
        .or_else(|| {
            world
                .get_resource::<PersistenceSystem>()
                .and_then(|ps| ps.snapshot_worker.as_ref())
        });

    if let Some(worker) = handle {
        if let Err(e) = worker.try_send_ship(record) {
            warn!("船隻 {} 背景持久化派發失敗: {}", record.ship_id, e);
        } else {
            debug!("船隻 {} 已派發至背景持久化佇列", record.ship_id);
        }
    }
}

/// 移除指定船隻（含附屬組件、阻擋、空間索引與持久化）
pub fn despawn_ship(world: &mut World, ship_id: u64) -> bool {
    let Some(hull_entity) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return false;
    };

    let (left, right, tillerman, hull_serial) = {
        let Ok(hull_ref) = world.get_entity(hull_entity) else {
            return false;
        };
        let comp = hull_ref.get::<ShipComponent>();
        let serial = hull_ref
            .get::<NetworkSerial>()
            .map(|s| s.serial)
            .unwrap_or(0);
        (
            comp.and_then(|c| c.left_plank),
            comp.and_then(|c| c.right_plank),
            comp.and_then(|c| c.tillerman),
            serial,
        )
    };

    let all_entities: Vec<Entity> = [Some(hull_entity), left, right, tillerman]
        .into_iter()
        .flatten()
        .collect();

    for entity in &all_entities {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(*entity);
        }
        if let Some(spatial) = world.get_resource::<SpatialIndex>() {
            spatial.grid_mut().remove(*entity);
        }
    }

    if let Some(mut registry) = world.get_resource_mut::<ShipRegistry>() {
        registry.ships.remove(&ship_id);
        if hull_serial != 0 {
            registry.hull_serial_to_id.remove(&hull_serial);
        }
        for entity in &all_entities {
            registry.component_to_ship.remove(entity);
        }
    }
    if let Some(mut blockers) = world.get_resource_mut::<ShipBlockers>() {
        blockers.unregister_ship(ship_id);
    }

    for entity in all_entities {
        world.despawn(entity);
    }

    let handle = world
        .get_resource::<ShipPersistenceResource>()
        .map(|r| &r.0)
        .or_else(|| {
            world
                .get_resource::<PersistenceSystem>()
                .and_then(|ps| ps.snapshot_worker.as_ref())
        });
    if let Some(worker) = handle {
        let _ = worker.try_delete_ship(ship_id);
    }

    true
}

// ============================================================================
// 預留後續擴充介面：T-04-06（舵手航向控制）與 T-04-08（舷梯開關與登離船）
// ============================================================================

/// 檢查指定角色是否具有操控船隻／開關上鎖舷梯之權限
#[must_use]
pub fn can_command_ship(world: &World, ship_id: u64, actor_serial: u32) -> bool {
    let Some(hull) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return false;
    };
    let Some(comp) = world
        .get_entity(hull)
        .ok()
        .and_then(|e| e.get::<ShipComponent>())
    else {
        return false;
    };
    comp.owner_serial == actor_serial || comp.co_owners.contains(&actor_serial)
}

/// 預留 `T-04-06`：設定船隻下錨／起錨狀態
pub fn set_ship_anchor(
    world: &mut World,
    ship_id: u64,
    actor_serial: u32,
    anchored: bool,
) -> Result<(), ShipControlError> {
    if !can_command_ship(world, ship_id, actor_serial) {
        if world
            .get_resource::<ShipRegistry>()
            .and_then(|r| r.get_ship_entity(ship_id))
            .is_none()
        {
            return Err(ShipControlError::ShipNotFound { ship_id });
        }
        return Err(ShipControlError::Unauthorized);
    }
    let Some(hull) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return Err(ShipControlError::ShipNotFound { ship_id });
    };
    let Some(mut comp) = world.get_mut::<ShipComponent>(hull) else {
        return Err(ShipControlError::ShipNotFound { ship_id });
    };
    comp.anchored = anchored;
    if anchored {
        comp.speed = ShipSpeed::Stop;
    }
    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }
    Ok(())
}

/// 預留 `T-04-06`：設定船隻目標航向與速度檔位
pub fn set_ship_heading_and_speed(
    world: &mut World,
    ship_id: u64,
    actor_serial: u32,
    heading: ShipFacing,
    speed: ShipSpeed,
) -> Result<(), ShipControlError> {
    if !can_command_ship(world, ship_id, actor_serial) {
        if world
            .get_resource::<ShipRegistry>()
            .and_then(|r| r.get_ship_entity(ship_id))
            .is_none()
        {
            return Err(ShipControlError::ShipNotFound { ship_id });
        }
        return Err(ShipControlError::Unauthorized);
    }
    let Some(hull) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return Err(ShipControlError::ShipNotFound { ship_id });
    };
    let Some(mut comp) = world.get_mut::<ShipComponent>(hull) else {
        return Err(ShipControlError::ShipNotFound { ship_id });
    };
    if comp.anchored && speed != ShipSpeed::Stop {
        return Err(ShipControlError::ShipAnchored);
    }
    comp.target_heading = heading;
    comp.speed = speed;
    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }
    Ok(())
}

/// 預留 `T-04-08`：切換舷梯開關狀態（上鎖時僅授權者可開啟）
pub fn toggle_ship_plank(
    world: &mut World,
    plank_entity: Entity,
    actor_serial: u32,
) -> Result<bool, ShipControlError> {
    let Some((ship_id, locked, current_open)) = world
        .get_entity(plank_entity)
        .ok()
        .and_then(|e| e.get::<ShipPlankComponent>())
        .map(|p| (p.ship_id, p.locked, p.is_open))
    else {
        return Err(ShipControlError::PlankNotFound);
    };

    if locked && !can_command_ship(world, ship_id, actor_serial) {
        return Err(ShipControlError::Unauthorized);
    }

    let next_open = !current_open;
    let side = world
        .get::<ShipPlankComponent>(plank_entity)
        .map(|p| p.side);
    let ship_facing = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
        .and_then(|hull| world.get::<ShipComponent>(hull))
        .map(|c| c.facing);

    if let Some(mut plank) = world.get_mut::<ShipPlankComponent>(plank_entity) {
        plank.is_open = next_open;
    }
    if let (Some(side), Some(facing)) = (side, ship_facing) {
        let next_item_id = crate::core::ecs::systems::ship_plank::plank_item_id_for_state(
            world, facing, side, next_open,
        );
        if let Some(mut item) = world.get_mut::<Item>(plank_entity) {
            item.item_id = next_item_id;
        }
    }
    if world.get::<Transform>(plank_entity).is_some() {
        let cfg = world
            .get_resource::<crate::core::ecs::systems::ship_plank::ShipPlankConfig>()
            .cloned()
            .unwrap_or_default();
        let sound_id = if next_open {
            cfg.open_sound_id
        } else {
            cfg.close_sound_id
        };
        crate::core::ecs::systems::ship_plank::broadcast_plank_state(
            world,
            plank_entity,
            sound_id,
            cfg.aoi_radius,
        );
    }
    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }
    Ok(next_open)
}

// ============================================================================
// T-04-06：舵手（Tillerman）語句指令解析與航向控制
// ============================================================================

/// 船隻轉向方向（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShipTurnDirection {
    /// 逆時針左轉 90°（Port / Turn Left）
    Left,
    /// 順時針右轉 90°（Starboard / Turn Right）
    Right,
    /// 掉頭 180°（Come About / Turn Around）
    Around,
}

/// 舵手（Tillerman）可解析之航行語句指令（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TillermanCommand {
    /// 起錨（解除固定狀態）
    RaiseAnchor,
    /// 下錨（強制停船並鎖定航行）
    DropAnchor,
    /// 停船
    Stop,
    /// 向前航行（沿船艏朝向）
    Forward { speed: ShipSpeed, one_step: bool },
    /// 向後航行（沿船尾方向，船艏朝向不變）
    Backward { speed: ShipSpeed, one_step: bool },
    /// 向左平移（相對船艏左舷方向，船艏朝向不變）
    DriftLeft { speed: ShipSpeed, one_step: bool },
    /// 向右平移（相對船艏右舷方向，船艏朝向不變）
    DriftRight { speed: ShipSpeed, one_step: bool },
    /// 船體轉向（更新目標朝向並標記待 `T-04-07` 執行船體旋轉）
    Turn { direction: ShipTurnDirection },
    /// 調整目前航行速度檔位（`slow` / `one` / `full`）
    SetSpeed { speed: ShipSpeed },
}

/// 船隻即時航行狀態組件（供 `T-04-07` 航行移動與碰撞系統消費）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipNavigationState {
    /// 目前實際平移方向（支援前進、後退、左右平移與船艏分離）
    pub move_heading: ShipFacing,
    /// 待 `T-04-07` 執行的船體旋轉請求（`Turn Left` / `Turn Right` / `Come About`）
    pub pending_turn: Option<ShipTurnDirection>,
    /// 是否為單步移動（`one` 指令，移動 1 格後由 `T-04-07` 自動歸零為 `ShipSpeed::Stop`）
    pub single_step: bool,
}

impl Default for ShipNavigationState {
    fn default() -> Self {
        Self {
            move_heading: ShipFacing::North,
            pending_turn: None,
            single_step: false,
        }
    }
}

/// 舵手語句控制可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TillermanSpeechConfig {
    /// `[待確認規格]` 是否要求發話者必須位於船體甲板範圍內（預設 `true`）
    pub require_on_deck: bool,
    /// `[待確認規格]` 非甲板模式或舵手距離檢核之最大 Chebyshev 距離（格，預設 `8`）
    pub max_command_range: i32,
    /// `[待確認規格]` 是否額外檢核發話者與舵手實體本身的距離（預設 `false`）
    pub enforce_tillerman_range: bool,
    /// `[待確認規格]` 是否允許 `co_owners` 授權船員操控船隻（預設 `true`）
    pub allow_co_owners: bool,
    /// `[待確認規格]` 是否要求發話者為活體且未暈眩（預設 `true`）
    pub require_alive_and_conscious: bool,
    /// `[待確認規格]` 是否透過網路橋接下發舵手語音確認／提示訊息（預設 `true`）
    pub send_feedback_messages: bool,
    /// `[待確認規格]` 自訂多語系或別名覆寫表（鍵為正規化後的小寫字串）
    pub command_aliases: HashMap<String, TillermanCommand>,
}

impl Default for TillermanSpeechConfig {
    fn default() -> Self {
        Self {
            require_on_deck: true,
            max_command_range: 8,
            enforce_tillerman_range: false,
            allow_co_owners: true,
            require_alive_and_conscious: true,
            send_feedback_messages: true,
            command_aliases: HashMap::new(),
        }
    }
}

/// 舵手語句控制拒絕／失敗原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TillermanCommandError {
    InvalidCommand,
    SpeakerNotFound,
    SpeakerMissingTransform,
    SpeakerDeadOrStunned,
    NotOnDeck,
    OutOfRange,
    Unauthorized { ship_id: u64 },
    ShipNotFound { ship_id: u64 },
    ShipAnchored { ship_id: u64 },
}

/// 舵手語句控制成功結果（反映更新後之船隻航行狀態）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TillermanDispatchResult {
    pub ship_id: u64,
    pub command: TillermanCommand,
    pub anchored: bool,
    pub speed: ShipSpeed,
    pub target_heading: ShipFacing,
    pub move_heading: ShipFacing,
    pub pending_turn: Option<ShipTurnDirection>,
    pub single_step: bool,
}

/// 計算船隻朝向逆時針左轉 90° 之方向
#[must_use]
pub const fn rotate_facing_left(facing: ShipFacing) -> ShipFacing {
    match facing {
        ShipFacing::North => ShipFacing::West,
        ShipFacing::West => ShipFacing::South,
        ShipFacing::South => ShipFacing::East,
        ShipFacing::East => ShipFacing::North,
    }
}

/// 計算船隻朝向順時針右轉 90° 之方向
#[must_use]
pub const fn rotate_facing_right(facing: ShipFacing) -> ShipFacing {
    match facing {
        ShipFacing::North => ShipFacing::East,
        ShipFacing::East => ShipFacing::South,
        ShipFacing::South => ShipFacing::West,
        ShipFacing::West => ShipFacing::North,
    }
}

/// 計算船隻朝向旋轉 180° 之相反方向
#[must_use]
pub const fn rotate_facing_around(facing: ShipFacing) -> ShipFacing {
    match facing {
        ShipFacing::North => ShipFacing::South,
        ShipFacing::South => ShipFacing::North,
        ShipFacing::East => ShipFacing::West,
        ShipFacing::West => ShipFacing::East,
    }
}

fn normalize_tillerman_text(text: &str) -> String {
    let trimmed = text.trim().trim_start_matches('[').trim();
    let mut normalized = String::with_capacity(trimmed.len());
    for word in trimmed.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(&word.to_ascii_lowercase());
    }
    normalized
}

/// 解析玩家語句是否為舵手（Tillerman）航行指令（`[待確認規格]`）
#[must_use]
pub fn parse_tillerman_command(
    text: &str,
    config: &TillermanSpeechConfig,
) -> Option<TillermanCommand> {
    let normalized = normalize_tillerman_text(text);
    if normalized.is_empty() {
        return None;
    }

    if let Some(&custom) = config.command_aliases.get(&normalized) {
        return Some(custom);
    }

    match normalized.as_str() {
        "raise anchor" | "weigh anchor" | "up anchor" | "起錨" | "起锚" => {
            Some(TillermanCommand::RaiseAnchor)
        }
        "drop anchor" | "lower anchor" | "anchor" | "下錨" | "下锚" => {
            Some(TillermanCommand::DropAnchor)
        }
        "stop" | "furl sail" | "halt" | "停船" | "停止" => Some(TillermanCommand::Stop),
        "turn left" | "port" | "左轉" | "左转" => Some(TillermanCommand::Turn {
            direction: ShipTurnDirection::Left,
        }),
        "turn right" | "starboard" | "右轉" | "右转" => Some(TillermanCommand::Turn {
            direction: ShipTurnDirection::Right,
        }),
        "come about" | "turn around" | "掉頭" | "掉头" | "迴轉" => {
            Some(TillermanCommand::Turn {
                direction: ShipTurnDirection::Around,
            })
        }
        "forward" | "ahead" | "unfurl sail" | "full ahead" | "前進" | "前进" => {
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        }
        "slow forward" | "forward slow" | "slow ahead" | "慢速前進" => {
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::Slow,
                one_step: false,
            })
        }
        "forward one" | "one forward" | "ahead one" | "前進一步" => {
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::One,
                one_step: true,
            })
        }
        "back" | "backward" | "backwards" | "reverse" | "後退" | "后退" => {
            Some(TillermanCommand::Backward {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        }
        "slow back" | "back slow" | "slow backward" | "慢速後退" => {
            Some(TillermanCommand::Backward {
                speed: ShipSpeed::Slow,
                one_step: false,
            })
        }
        "back one" | "one back" | "backward one" | "後退一步" => {
            Some(TillermanCommand::Backward {
                speed: ShipSpeed::One,
                one_step: true,
            })
        }
        "left" | "drift left" | "向左" | "左移" => Some(TillermanCommand::DriftLeft {
            speed: ShipSpeed::Full,
            one_step: false,
        }),
        "slow left" | "left slow" => Some(TillermanCommand::DriftLeft {
            speed: ShipSpeed::Slow,
            one_step: false,
        }),
        "left one" | "one left" => Some(TillermanCommand::DriftLeft {
            speed: ShipSpeed::One,
            one_step: true,
        }),
        "right" | "drift right" | "向右" | "右移" => Some(TillermanCommand::DriftRight {
            speed: ShipSpeed::Full,
            one_step: false,
        }),
        "slow right" | "right slow" => Some(TillermanCommand::DriftRight {
            speed: ShipSpeed::Slow,
            one_step: false,
        }),
        "right one" | "one right" => Some(TillermanCommand::DriftRight {
            speed: ShipSpeed::One,
            one_step: true,
        }),
        "slow" | "慢速" => Some(TillermanCommand::SetSpeed {
            speed: ShipSpeed::Slow,
        }),
        "one" | "單步" => Some(TillermanCommand::SetSpeed {
            speed: ShipSpeed::One,
        }),
        "full" | "全速" => Some(TillermanCommand::SetSpeed {
            speed: ShipSpeed::Full,
        }),
        _ => None,
    }
}

fn is_speaker_alive_and_conscious(world: &World, speaker_entity: Entity) -> bool {
    let Ok(entity_ref) = world.get_entity(speaker_entity) else {
        return false;
    };
    let player_alive = entity_ref
        .get::<Player>()
        .is_none_or(|player| player.is_alive());
    let stats_alive = entity_ref
        .get::<CombatStats>()
        .is_none_or(|stats| stats.is_alive());
    let not_stunned = !entity_ref
        .get::<Mobile>()
        .is_some_and(|mobile| mobile.is_stunned);
    player_alive && stats_alive && not_stunned
}

fn resolve_commanded_ship(
    world: &World,
    sx: i32,
    sy: i32,
    map_id: u8,
    config: &TillermanSpeechConfig,
) -> Result<(u64, Entity), TillermanCommandError> {
    let registry = world
        .get_resource::<ShipRegistry>()
        .ok_or(TillermanCommandError::NotOnDeck)?;

    if let Some(ship_id) = world
        .get_resource::<ShipBlockers>()
        .and_then(|blockers| blockers.ship_at(sx, sy, map_id))
    {
        let hull = registry
            .get_ship_entity(ship_id)
            .ok_or(TillermanCommandError::ShipNotFound { ship_id })?;

        if config.enforce_tillerman_range
            && let Some(tillerman_entity) = world
                .get_entity(hull)
                .ok()
                .and_then(|e| e.get::<ShipComponent>())
                .and_then(|s| s.tillerman)
            && let Some(t_tf) = world.get::<Transform>(tillerman_entity)
        {
            let tx = t_tf.position.x.round() as i32;
            let ty = t_tf.position.y.round() as i32;
            if t_tf.map_id != map_id || !is_within_aoi(sx, sy, tx, ty, config.max_command_range) {
                return Err(TillermanCommandError::OutOfRange);
            }
        }
        return Ok((ship_id, hull));
    }

    if config.require_on_deck {
        return Err(TillermanCommandError::NotOnDeck);
    }

    // 非甲板模式（`[待確認規格]`）：於有效控制距離內尋找最近之船隻舵手／船體
    let mut best: Option<(i32, u64, Entity)> = None;
    for (&ship_id, &hull) in &registry.ships {
        let Some(ship_comp) = world.get::<ShipComponent>(hull) else {
            continue;
        };
        let ref_entity = ship_comp.tillerman.unwrap_or(hull);
        let Some(tf) = world.get::<Transform>(ref_entity) else {
            continue;
        };
        if tf.map_id != map_id {
            continue;
        }
        let rx = tf.position.x.round() as i32;
        let ry = tf.position.y.round() as i32;
        if !is_within_aoi(sx, sy, rx, ry, config.max_command_range) {
            continue;
        }
        let dist = (sx - rx).abs().max((sy - ry).abs());
        if best.is_none_or(|(best_dist, _, _)| dist < best_dist) {
            best = Some((dist, ship_id, hull));
        }
    }

    best.map(|(_, ship_id, hull)| (ship_id, hull))
        .ok_or(TillermanCommandError::OutOfRange)
}

fn can_actor_command_ship_with_config(
    ship: &ShipComponent,
    actor_serial: u32,
    config: &TillermanSpeechConfig,
) -> bool {
    ship.owner_serial == actor_serial
        || (config.allow_co_owners && ship.co_owners.contains(&actor_serial))
}

/// 執行舵手語句指令解析、位置／權限檢核與航行狀態更新（`T-04-06`）
pub fn execute_tillerman_speech_command(
    world: &mut World,
    speaker_entity: Entity,
    speaker_serial: u32,
    text: &str,
) -> Result<TillermanDispatchResult, TillermanCommandError> {
    let config = world
        .get_resource::<TillermanSpeechConfig>()
        .cloned()
        .unwrap_or_default();

    let command =
        parse_tillerman_command(text, &config).ok_or(TillermanCommandError::InvalidCommand)?;

    if world.get_entity(speaker_entity).is_err() {
        return Err(TillermanCommandError::SpeakerNotFound);
    }

    if config.require_alive_and_conscious && !is_speaker_alive_and_conscious(world, speaker_entity)
    {
        return Err(TillermanCommandError::SpeakerDeadOrStunned);
    }

    let (sx, sy, map_id) = world
        .get::<Transform>(speaker_entity)
        .map(|tf| {
            (
                tf.position.x.round() as i32,
                tf.position.y.round() as i32,
                tf.map_id,
            )
        })
        .ok_or(TillermanCommandError::SpeakerMissingTransform)?;

    let (ship_id, hull) = resolve_commanded_ship(world, sx, sy, map_id, &config)?;

    let current_ship = world
        .get::<ShipComponent>(hull)
        .cloned()
        .ok_or(TillermanCommandError::ShipNotFound { ship_id })?;

    if !can_actor_command_ship_with_config(&current_ship, speaker_serial, &config) {
        return Err(TillermanCommandError::Unauthorized { ship_id });
    }

    let mut nav = world
        .get::<ShipNavigationState>(hull)
        .copied()
        .unwrap_or(ShipNavigationState {
            move_heading: current_ship.target_heading,
            pending_turn: None,
            single_step: false,
        });

    let mut next_anchored = current_ship.anchored;
    let mut next_speed = current_ship.speed;
    let mut next_target_heading = current_ship.target_heading;

    match command {
        TillermanCommand::RaiseAnchor => {
            next_anchored = false;
        }
        TillermanCommand::DropAnchor => {
            next_anchored = true;
            next_speed = ShipSpeed::Stop;
            nav.pending_turn = None;
            nav.single_step = false;
        }
        TillermanCommand::Stop => {
            next_speed = ShipSpeed::Stop;
            nav.pending_turn = None;
            nav.single_step = false;
        }
        TillermanCommand::Forward { speed, one_step } => {
            if next_anchored {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            next_target_heading = current_ship.facing;
            next_speed = speed;
            nav.move_heading = current_ship.facing;
            nav.pending_turn = None;
            nav.single_step = one_step;
        }
        TillermanCommand::Backward { speed, one_step } => {
            if next_anchored {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            let backward_heading = rotate_facing_around(current_ship.facing);
            next_target_heading = backward_heading;
            next_speed = speed;
            nav.move_heading = backward_heading;
            nav.pending_turn = None;
            nav.single_step = one_step;
        }
        TillermanCommand::DriftLeft { speed, one_step } => {
            if next_anchored {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            let left_heading = rotate_facing_left(current_ship.facing);
            next_target_heading = left_heading;
            next_speed = speed;
            nav.move_heading = left_heading;
            nav.pending_turn = None;
            nav.single_step = one_step;
        }
        TillermanCommand::DriftRight { speed, one_step } => {
            if next_anchored {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            let right_heading = rotate_facing_right(current_ship.facing);
            next_target_heading = right_heading;
            next_speed = speed;
            nav.move_heading = right_heading;
            nav.pending_turn = None;
            nav.single_step = one_step;
        }
        TillermanCommand::Turn { direction } => {
            if next_anchored {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            let turned_heading = match direction {
                ShipTurnDirection::Left => rotate_facing_left(current_ship.facing),
                ShipTurnDirection::Right => rotate_facing_right(current_ship.facing),
                ShipTurnDirection::Around => rotate_facing_around(current_ship.facing),
            };
            next_target_heading = turned_heading;
            nav.move_heading = turned_heading;
            nav.pending_turn = Some(direction);
            nav.single_step = false;
        }
        TillermanCommand::SetSpeed { speed } => {
            if next_anchored && speed != ShipSpeed::Stop {
                return Err(TillermanCommandError::ShipAnchored { ship_id });
            }
            next_speed = speed;
            nav.single_step = speed == ShipSpeed::One;
        }
    }

    if let Some(mut ship_mut) = world.get_mut::<ShipComponent>(hull) {
        ship_mut.anchored = next_anchored;
        ship_mut.speed = next_speed;
        ship_mut.target_heading = next_target_heading;
    }

    if let Some(mut nav_mut) = world.get_mut::<ShipNavigationState>(hull) {
        *nav_mut = nav;
    } else {
        world.entity_mut(hull).insert(nav);
    }

    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }

    debug!(
        ship_id,
        speaker_serial,
        ?command,
        anchored = next_anchored,
        ?next_speed,
        ?next_target_heading,
        "舵手指令已更新船隻航行狀態"
    );

    Ok(TillermanDispatchResult {
        ship_id,
        command,
        anchored: next_anchored,
        speed: next_speed,
        target_heading: next_target_heading,
        move_heading: nav.move_heading,
        pending_turn: nav.pending_turn,
        single_step: nav.single_step,
    })
}

pub(crate) fn send_tillerman_feedback(
    world: &mut World,
    session_id: SessionId,
    ship_id: u64,
    message: &str,
) {
    let (tillerman_serial, tillerman_name) = world
        .get_resource::<ShipRegistry>()
        .and_then(|reg| reg.get_ship_entity(ship_id))
        .and_then(|hull| world.get::<ShipComponent>(hull))
        .and_then(|ship| ship.tillerman)
        .map(|t_ent| {
            let serial = world
                .get::<NetworkSerial>(t_ent)
                .map(|s| s.serial)
                .unwrap_or(0xFFFF_FFFF);
            let name = world
                .get::<TillermanComponent>(t_ent)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Tillerman".to_string());
            (serial, name)
        })
        .unwrap_or((0xFFFF_FFFF, "Tillerman".to_string()));

    let packet = UoPacket::MessageUnicode {
        serial: tillerman_serial,
        body_type: 0x0190,
        speech_type: 0x00,
        hue: 0x003B,
        font: 0x0003,
        language: "ENU".to_string(),
        name: tillerman_name,
        text: message.to_string(),
    };

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("⚠️ 舵手語音回饋傳送失敗 ({}): {}", session_id, e);
    }
}

/// 攔截並處理玩家語音中的舵手（Tillerman）指令（供 `network_bridge` 語句路由呼叫）
///
/// 回傳 `true` 表示語句已作為有效舵手指令（或已授權但下錨提示）消費；
/// 非舵手指令、非甲板／超距或無權限時回傳 `false`，不影響一般語音廣播且不修改船隻狀態。
pub fn handle_tillerman_speech_command(
    world: &mut World,
    session_id: SessionId,
    speaker_entity: Entity,
    speaker_serial: u32,
    text: &str,
) -> bool {
    let send_feedback = world
        .get_resource::<TillermanSpeechConfig>()
        .map(|cfg| cfg.send_feedback_messages)
        .unwrap_or(true);

    match execute_tillerman_speech_command(world, speaker_entity, speaker_serial, text) {
        Ok(result) => {
            if send_feedback {
                let msg = match result.command {
                    TillermanCommand::RaiseAnchor => "The anchor is raised, Captain.",
                    TillermanCommand::DropAnchor => "The anchor is dropped, Captain.",
                    TillermanCommand::Stop => "Full stop, Captain.",
                    _ => "Aye, Captain!",
                };
                send_tillerman_feedback(world, session_id, result.ship_id, msg);
            }
            true
        }
        Err(TillermanCommandError::ShipAnchored { ship_id }) => {
            if send_feedback {
                send_tillerman_feedback(
                    world,
                    session_id,
                    ship_id,
                    "Ar, the anchor is down, Captain!",
                );
            }
            true
        }
        Err(_) => false,
    }
}

pub use crate::core::ecs::systems::ship_navigation::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{
        AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
    };
    use crate::persistence::{PersistenceStorage, StorageConfig};

    fn water_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z,
                flags: tile_flags::WET,
            },
            statics: Vec::new(),
        }
    }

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

    fn shallow_reef_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z,
                flags: tile_flags::WET,
            },
            statics: vec![StaticTileSample {
                item_id: 0x1771, // 礁岩 / 淺灘障礙
                z,
                height: 5,
                hue: 0,
                flags: tile_flags::IMPASSABLE | tile_flags::SURFACE,
            }],
        }
    }

    fn build_ocean_world(map_width: u16, map_height: u16) -> World {
        let mut mem = MemoryTerrain::new().with_flat_map(0, map_width, map_height, -5);
        for x in 0..map_width {
            for y in 0..map_height {
                mem = mem.with_tile(0, x, y, water_col(-5));
            }
        }
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<ShipRegistry>();
        world.init_resource::<ShipBlockers>();
        world.init_resource::<ShipPlacementConfig>();
        world
    }

    fn spawn_deed(world: &mut World, ship_type: ShipType, bound_owner: Option<u32>) -> Entity {
        world
            .spawn((
                Item {
                    item_id: 0x14F2,
                    name: format!("{} Deed", ship_type.display_name()),
                    amount: 1,
                    ..Item::default()
                },
                ShipDeedComponent {
                    ship_type,
                    preferred_facing: ShipFacing::North,
                    bound_owner_serial: bound_owner,
                },
            ))
            .id()
    }

    #[test]
    fn rejects_land_and_shallow_tiles_while_preserving_deed() {
        let mut mem = MemoryTerrain::new().with_flat_map(0, 40, 40, -5);
        for x in 0..40u16 {
            for y in 0..40u16 {
                mem = mem.with_tile(0, x, y, water_col(-5));
            }
        }
        // 在 (20, 20) 附近放置一格陸地與一格淺灘礁岩
        mem = mem
            .with_tile(0, 21, 20, grass_col(0))
            .with_tile(0, 15, 15, shallow_reef_col(-5));

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<EntityMappingManager>();

        let deed = spawn_deed(&mut world, ShipType::Small, Some(0x1001));

        // 1. 嘗試放於含陸地之水域 -> 應拒絕並保留地契
        let err_land = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x1001,
                actor_account_id: Some("cap".to_string()),
                map_id: 0,
                target_x: 20,
                target_y: 20,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect_err("land tile must reject ship placement");
        assert!(matches!(
            err_land,
            ShipPlacementError::LandOrNonWater { .. }
        ));
        assert!(world.get_entity(deed).is_ok(), "deed must remain intact");

        // 2. 嘗試放於含淺灘障礙之水域 -> 應拒絕並保留地契
        let err_shallow = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x1001,
                actor_account_id: Some("cap".to_string()),
                map_id: 0,
                target_x: 15,
                target_y: 15,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect_err("shallow reef tile must reject ship placement");
        assert!(matches!(
            err_shallow,
            ShipPlacementError::ShallowOrBlocked { .. }
        ));
        assert!(world.get_entity(deed).is_ok(), "deed must remain intact");
    }

    #[test]
    fn rejects_unauthorized_and_non_deed_and_overlapping_requests() {
        let mut world = build_ocean_world(60, 60);
        let not_deed = world.spawn(Item::new(0x0EED, "Gold")).id();

        let err_not_deed = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: not_deed,
                actor_serial: 0x1001,
                actor_account_id: None,
                map_id: 0,
                target_x: 30,
                target_y: 30,
                facing: None,
                ship_name: None,
            },
        )
        .expect_err("non-deed item must be rejected");
        assert_eq!(err_not_deed, ShipPlacementError::NotAShipDeed);

        let deed = spawn_deed(&mut world, ShipType::Small, Some(0x1001));
        let err_unauth = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x9999,
                actor_account_id: None,
                map_id: 0,
                target_x: 30,
                target_y: 30,
                facing: None,
                ship_name: None,
            },
        )
        .expect_err("unauthorized actor must be rejected");
        assert_eq!(err_unauth, ShipPlacementError::UnauthorizedActor);
        assert!(world.get_entity(deed).is_ok(), "deed must remain intact");

        // 合法放置第一艘船
        let spawned = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x1001,
                actor_account_id: None,
                map_id: 0,
                target_x: 30,
                target_y: 30,
                facing: Some(ShipFacing::North),
                ship_name: Some("Wave Rider".to_string()),
            },
        )
        .expect("valid ocean placement should succeed");
        assert!(world.get_entity(deed).is_err(), "deed should be consumed");

        // 嘗試於重疊座標放置第二艘船 -> 應拒絕
        let deed2 = spawn_deed(&mut world, ShipType::Small, None);
        let err_overlap = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed2,
                actor_serial: 0x1002,
                actor_account_id: None,
                map_id: 0,
                target_x: 32,
                target_y: 31,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect_err("overlapping ship placement must be rejected");
        assert!(matches!(
            err_overlap,
            ShipPlacementError::OverlapsExistingShip {
                existing_ship_id,
                ..
            } if existing_ship_id == spawned.ship_id
        ));
    }

    #[test]
    fn spawns_complete_multi_and_restores_across_restart() {
        let temp_dir = tempfile::tempdir().expect("create tempdir");
        let storage_cfg = StorageConfig::new(temp_dir.path());
        let storage = PersistenceStorage::open(&storage_cfg).expect("open storage");
        let worker = SnapshotPersistenceHandle::spawn_with_stores(
            storage.entity_store(),
            Some(storage.guild_store()),
            Some(storage.ship_store()),
            64,
        )
        .expect("spawn snapshot worker");

        let mut world = build_ocean_world(80, 80);
        world.insert_resource(ShipPersistenceResource(worker.clone()));

        let deed = spawn_deed(&mut world, ShipType::Medium, Some(0x2001));
        let spawned = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x2001,
                actor_account_id: Some("admiral".to_string()),
                map_id: 0,
                target_x: 40,
                target_y: 40,
                facing: Some(ShipFacing::East),
                ship_name: Some("SS Horizon".to_string()),
            },
        )
        .expect("valid placement");

        // 驗證組件、空間索引與阻擋表皆已建立
        assert!(world.resource::<ShipBlockers>().is_blocked(40, 40, 0));
        assert_eq!(world.resource::<ShipRegistry>().ship_count(), 1);
        assert!(
            world
                .resource::<SpatialIndex>()
                .grid()
                .contains(spawned.hull_entity)
        );
        assert!(
            world
                .resource::<SpatialIndex>()
                .grid()
                .contains(spawned.tillerman_entity)
        );

        // 測試預留控制與舷梯介面
        assert!(can_command_ship(&world, spawned.ship_id, 0x2001));
        assert!(!can_command_ship(&world, spawned.ship_id, 0x9999));
        assert_eq!(
            toggle_ship_plank(&mut world, spawned.left_plank_entity, 0x9999),
            Err(ShipControlError::Unauthorized)
        );
        assert_eq!(
            toggle_ship_plank(&mut world, spawned.left_plank_entity, 0x2001),
            Ok(true)
        );

        // 等待背景寫入完成
        worker
            .flush_blocking(std::time::Duration::from_secs(3))
            .expect("flush worker");

        // 模擬伺服器重啟：從 SQLite 讀取並於全新 World 重建
        let loaded_records = storage.ship_store().load_ships().expect("load ships");
        assert_eq!(loaded_records.len(), 1);
        assert_eq!(loaded_records[0].components.len(), 3);

        let mut restarted_world = build_ocean_world(80, 80);
        let restored = restore_ships_from_records(&mut restarted_world, &loaded_records)
            .expect("restore ships");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].ship_id, spawned.ship_id);
        assert_eq!(restored[0].hull_serial, spawned.hull_serial);
        assert!(
            restarted_world
                .resource::<ShipBlockers>()
                .is_blocked(40, 40, 0)
        );
        let restored_left = restarted_world
            .get::<ShipPlankComponent>(restored[0].left_plank_entity)
            .expect("left plank restored");
        assert!(restored_left.is_open, "plank open state must persist");
    }

    fn spawn_test_player(
        world: &mut World,
        x: i32,
        y: i32,
        map_id: u8,
        alive: bool,
        stunned: bool,
    ) -> Entity {
        let mut player = Player::default();
        player.character_name = "Captain".to_string();
        if !alive {
            player.hit_points = 0;
        }
        let mut mobile = Mobile::default();
        mobile.is_stunned = stunned;
        world
            .spawn((
                player,
                mobile,
                Transform::new(Vec3::new(x as f32, y as f32, 0.0), map_id, 0),
            ))
            .id()
    }

    #[test]
    fn tillerman_parses_navigation_commands_and_custom_aliases() {
        let mut config = TillermanSpeechConfig::default();
        assert_eq!(
            parse_tillerman_command("  Raise Anchor ", &config),
            Some(TillermanCommand::RaiseAnchor)
        );
        assert_eq!(
            parse_tillerman_command("drop anchor", &config),
            Some(TillermanCommand::DropAnchor)
        );
        assert_eq!(
            parse_tillerman_command("Forward", &config),
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        );
        assert_eq!(
            parse_tillerman_command("slow forward", &config),
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::Slow,
                one_step: false,
            })
        );
        assert_eq!(
            parse_tillerman_command("forward one", &config),
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::One,
                one_step: true,
            })
        );
        assert_eq!(
            parse_tillerman_command("back", &config),
            Some(TillermanCommand::Backward {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        );
        assert_eq!(
            parse_tillerman_command("drift left", &config),
            Some(TillermanCommand::DriftLeft {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        );
        assert_eq!(
            parse_tillerman_command("right one", &config),
            Some(TillermanCommand::DriftRight {
                speed: ShipSpeed::One,
                one_step: true,
            })
        );
        assert_eq!(
            parse_tillerman_command("turn left", &config),
            Some(TillermanCommand::Turn {
                direction: ShipTurnDirection::Left,
            })
        );
        assert_eq!(
            parse_tillerman_command("starboard", &config),
            Some(TillermanCommand::Turn {
                direction: ShipTurnDirection::Right,
            })
        );
        assert_eq!(
            parse_tillerman_command("come about", &config),
            Some(TillermanCommand::Turn {
                direction: ShipTurnDirection::Around,
            })
        );
        assert_eq!(
            parse_tillerman_command("停船", &config),
            Some(TillermanCommand::Stop)
        );
        assert_eq!(parse_tillerman_command("hello tillerman", &config), None);
        assert_eq!(parse_tillerman_command("   ", &config), None);

        config.command_aliases.insert(
            "full steam".to_string(),
            TillermanCommand::Forward {
                speed: ShipSpeed::Full,
                one_step: false,
            },
        );
        assert_eq!(
            parse_tillerman_command("Full Steam", &config),
            Some(TillermanCommand::Forward {
                speed: ShipSpeed::Full,
                one_step: false,
            })
        );
    }

    #[test]
    fn tillerman_authorized_player_updates_speed_and_heading_and_persists() {
        let mut world = build_ocean_world(80, 80);
        let deed = spawn_deed(&mut world, ShipType::Small, Some(0x2001));
        let spawned = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x2001,
                actor_account_id: Some("acct_cap".to_string()),
                map_id: 0,
                target_x: 40,
                target_y: 40,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect("place ship");

        // 加入一位 co-owner 船員
        if let Some(mut ship_mut) = world.get_mut::<ShipComponent>(spawned.hull_entity) {
            ship_mut.co_owners.push(0x2002);
        }

        let owner_ent = spawn_test_player(&mut world, 40, 40, 0, true, false);
        let co_owner_ent = spawn_test_player(&mut world, 40, 39, 0, true, false);

        // 預設起錨前發動前進應被下錨狀態阻擋
        assert_eq!(
            execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "forward"),
            Err(TillermanCommandError::ShipAnchored {
                ship_id: spawned.ship_id,
            })
        );

        // 起錨
        let res = execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "raise anchor")
            .expect("raise anchor");
        assert!(!res.anchored);
        assert_eq!(res.speed, ShipSpeed::Stop);

        // 授權 co-owner 下達前進指令
        let res = execute_tillerman_speech_command(&mut world, co_owner_ent, 0x2002, "forward")
            .expect("co-owner forward");
        assert_eq!(res.speed, ShipSpeed::Full);
        assert_eq!(res.target_heading, ShipFacing::North);
        assert_eq!(res.move_heading, ShipFacing::North);
        assert!(!res.single_step);

        // 左轉（North -> West）
        let res = execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "turn left")
            .expect("turn left");
        assert_eq!(res.target_heading, ShipFacing::West);
        assert_eq!(res.pending_turn, Some(ShipTurnDirection::Left));

        // 單步後退（North 的反方向為 South）
        let res = execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "back one")
            .expect("back one");
        assert_eq!(res.speed, ShipSpeed::One);
        assert_eq!(res.target_heading, ShipFacing::South);
        assert_eq!(res.move_heading, ShipFacing::South);
        assert!(res.single_step);

        // 右平移（North 的右舷為 East）
        let res = execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "slow right")
            .expect("slow right");
        assert_eq!(res.speed, ShipSpeed::Slow);
        assert_eq!(res.target_heading, ShipFacing::East);
        assert_eq!(res.move_heading, ShipFacing::East);
        assert!(!res.single_step);

        // 下錨並停船
        let res = execute_tillerman_speech_command(&mut world, owner_ent, 0x2001, "drop anchor")
            .expect("drop anchor");
        assert!(res.anchored);
        assert_eq!(res.speed, ShipSpeed::Stop);

        let ship = world
            .get::<ShipComponent>(spawned.hull_entity)
            .expect("ship");
        assert!(ship.anchored);
        assert_eq!(ship.speed, ShipSpeed::Stop);
        assert_eq!(ship.target_heading, ShipFacing::East);
    }

    #[test]
    fn tillerman_rejects_unauthorized_off_deck_out_of_range_and_incapacitated_speakers() {
        let mut world = build_ocean_world(80, 80);
        let deed = spawn_deed(&mut world, ShipType::Small, Some(0x2001));
        let spawned = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x2001,
                actor_account_id: None,
                map_id: 0,
                target_x: 40,
                target_y: 40,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect("place ship");

        let owner_deck = spawn_test_player(&mut world, 40, 40, 0, true, false);
        execute_tillerman_speech_command(&mut world, owner_deck, 0x2001, "raise anchor")
            .expect("raise anchor");

        // 1. 無權限玩家於甲板上發話：安全拒絕且船隻狀態不變
        let stranger_deck = spawn_test_player(&mut world, 40, 40, 0, true, false);
        assert_eq!(
            execute_tillerman_speech_command(&mut world, stranger_deck, 0x9999, "forward"),
            Err(TillermanCommandError::Unauthorized {
                ship_id: spawned.ship_id,
            })
        );

        // 2. 船主在非甲板／陸地位置發話：拒絕
        let owner_land = spawn_test_player(&mut world, 10, 10, 0, true, false);
        assert_eq!(
            execute_tillerman_speech_command(&mut world, owner_land, 0x2001, "forward"),
            Err(TillermanCommandError::NotOnDeck)
        );

        // 3. 若關閉 require_on_deck，超距仍應被拒絕，距離內可操控
        world.insert_resource(TillermanSpeechConfig {
            require_on_deck: false,
            max_command_range: 5,
            ..Default::default()
        });
        assert_eq!(
            execute_tillerman_speech_command(&mut world, owner_land, 0x2001, "forward"),
            Err(TillermanCommandError::OutOfRange)
        );

        // 4. 死亡或暈眩的船主於甲板上發話：拒絕
        let dead_owner = spawn_test_player(&mut world, 40, 40, 0, false, false);
        assert_eq!(
            execute_tillerman_speech_command(&mut world, dead_owner, 0x2001, "forward"),
            Err(TillermanCommandError::SpeakerDeadOrStunned)
        );
        let stunned_owner = spawn_test_player(&mut world, 40, 40, 0, true, true);
        assert_eq!(
            execute_tillerman_speech_command(&mut world, stunned_owner, 0x2001, "forward"),
            Err(TillermanCommandError::SpeakerDeadOrStunned)
        );

        // 5. 無效指令安全忽略
        assert_eq!(
            execute_tillerman_speech_command(&mut world, owner_deck, 0x2001, "random chat"),
            Err(TillermanCommandError::InvalidCommand)
        );

        let ship = world
            .get::<ShipComponent>(spawned.hull_entity)
            .expect("ship");
        assert_eq!(ship.speed, ShipSpeed::Stop);
    }

    #[test]
    fn tillerman_speech_bridge_intercepts_authorized_commands_and_preserves_unmatched_chat() {
        use crate::core::network_bridge::{
            NetToEcsCommand, create_network_bridge, process_network_commands_in_world,
        };
        use std::net::SocketAddr;

        let mut world = build_ocean_world(80, 80);
        let (sender, bridge) = create_network_bridge(16, 16);
        world.insert_resource(bridge);

        let deed = spawn_deed(&mut world, ShipType::Small, Some(0x2001));
        let spawned = place_ship_from_deed(
            &mut world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: 0x2001,
                actor_account_id: None,
                map_id: 0,
                target_x: 40,
                target_y: 40,
                facing: Some(ShipFacing::North),
                ship_name: None,
            },
        )
        .expect("place ship");

        let sid_cap = sender.allocate_session_id();
        let (tx_cap, mut rx_cap) = sender.create_outbound_channel();
        let sid_other = sender.allocate_session_id();
        let (tx_other, mut rx_other) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("valid addr");

        for (sid, out_tx, serial, name, x, y) in [
            (sid_cap, tx_cap, 0x2001u32, "Captain", 40, 40),
            (sid_other, tx_other, 0x9999u32, "Sailor", 40, 41),
        ] {
            sender
                .try_send(NetToEcsCommand::SessionConnected {
                    session_id: sid,
                    addr,
                    outbound_tx: out_tx,
                })
                .expect("session connected");
            sender
                .try_send(NetToEcsCommand::PlayerEnterWorld {
                    session_id: sid,
                    account: format!("acc_{serial}"),
                    character_name: name.to_string(),
                    player_serial: serial,
                    player_entity_id: u64::from(serial),
                    x,
                    y,
                    z: 0,
                    map_id: 0,
                    facing: 0,
                    profile: Box::default(),
                })
                .expect("enter world");
        }
        process_network_commands_in_world(&mut world);
        while rx_cap.try_recv().is_ok() {}
        while rx_other.try_recv().is_ok() {}

        // 1. 船長發出起錨與前進指令：被舵手攔截，船長收到舵手回應，旁人不會收到廣播聊天
        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: sid_cap,
                speaker_serial: 0x2001,
                speech_type: 0,
                hue: 0x0034,
                font: 3,
                language: "ENU".to_string(),
                text: "raise anchor".to_string(),
                keywords: Vec::new(),
                unicode: true,
            })
            .expect("send raise anchor");
        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: sid_cap,
                speaker_serial: 0x2001,
                speech_type: 0,
                hue: 0x0034,
                font: 3,
                language: "ENU".to_string(),
                text: "forward".to_string(),
                keywords: Vec::new(),
                unicode: true,
            })
            .expect("send forward");
        process_network_commands_in_world(&mut world);

        let ship = world
            .get::<ShipComponent>(spawned.hull_entity)
            .expect("ship");
        assert!(!ship.anchored);
        assert_eq!(ship.speed, ShipSpeed::Full);
        assert_eq!(ship.target_heading, ShipFacing::North);

        let mut cap_msgs = Vec::new();
        while let Ok(ev) = rx_cap.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) = ev {
                cap_msgs.push(text);
            }
        }
        assert!(cap_msgs.iter().any(|m| m.contains("anchor is raised")));
        assert!(cap_msgs.iter().any(|m| m.contains("Aye, Captain!")));
        assert!(
            rx_other.try_recv().is_err(),
            "已消費的舵手指令不應作為一般聊天廣播給旁人"
        );

        // 2. 無權限船員喊 stop：不影響船隻速度，且照常作為一般語音廣播
        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: sid_other,
                speaker_serial: 0x9999,
                speech_type: 0,
                hue: 0x0034,
                font: 3,
                language: "ENU".to_string(),
                text: "stop".to_string(),
                keywords: Vec::new(),
                unicode: true,
            })
            .expect("send unauthorized stop");
        process_network_commands_in_world(&mut world);

        let ship = world
            .get::<ShipComponent>(spawned.hull_entity)
            .expect("ship");
        assert_eq!(ship.speed, ShipSpeed::Full);
        assert!(
            matches!(
                rx_other.try_recv(),
                Ok(EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })) if text == "stop"
            ),
            "無權限玩家語句不應被舵手消費"
        );
    }
}
