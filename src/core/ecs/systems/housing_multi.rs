//! 房屋 Multi 結構生成、碰撞同步與持久化重建（`T-04-02`）
//!
//! 依 `T-04-01` 的 [`VerifiedHousePlacement`] 與可設定的 Multi 定義生成完整房屋實體群
//! （Multi 主體、地板、牆體、附屬門窗 [`DoorComponent`] 與門牌），同步至
//! [`HouseBlockers`]／[`DoorBlockers`]／`SpatialIndex`，並透過 `T-01-06` 的門扇狀態機
//! 維持開關碰撞。持久化沿用背景快照管線寫入 SQLite，重啟後由
//! [`restore_houses_from_records`] 完整重建；拆除時由 [`demolish_house`] 清除所有實體、
//! 阻擋與索引並提供退契鉤子。
//!
//! `[待確認規格]`：Multi 定義檔格式、元件偏移座標、門牌資料與拆除退契規則目前採
//! 可設定參數與 ServUO/ClassicUO 基準預設值，後續可依 `.rpx`/Multi 定義檔調整。

use std::collections::{HashMap, HashSet};

use bevy_ecs::prelude::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, NetworkSync, Player, Transform};
use crate::core::ecs::systems::housing::{
    HouseBlockers, HouseDeedComponent, HouseMultiSpec, HousePlacementConfig,
    VerifiedHousePlacement, confirm_house_placement,
};
use crate::core::ecs::systems::housing_access::{HouseAccessComponent, HouseDoorLink};
use crate::core::ecs::systems::housing_items::{
    HouseItemLockComponent, HouseLockdownComponent, HouseSecureComponent,
};
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::world_objects::{DoorBlockers, DoorComponent};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{ItemLocation, world_item_packet};
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, is_within_aoi,
};
use crate::core::spatial::system::SpatialIndex;
use crate::network::codec::UoPacket;
use crate::persistence::{
    HouseComponentKind, HouseComponentRecord, HouseRecord, SnapshotPersistenceHandle,
};

/// 預設地板圖形（`[待確認規格]`）
pub const DEFAULT_HOUSE_FLOOR_ITEM_ID: u16 = 0x0006;
/// 預設牆體圖形（`[待確認規格]`）
pub const DEFAULT_HOUSE_WALL_ITEM_ID: u16 = 0x0008;
/// 預設門扇關閉圖形（`[待確認規格]`，沿用 `T-01-06` 門扇）
pub const DEFAULT_HOUSE_DOOR_CLOSED_ID: u16 = 0x0685;
/// 預設門扇開啟圖形（`[待確認規格]`）
pub const DEFAULT_HOUSE_DOOR_OPEN_ID: u16 = 0x0686;
/// 預設門牌圖形（`[待確認規格]`）
pub const DEFAULT_HOUSE_SIGN_ITEM_ID: u16 = 0x0B1A;

/// 單一房屋 Multi 元件定義（基準朝向：北）
///
/// `[待確認規格]`：實際 `item_id`、`offset` 與門扇開關位移需依 `multi.mul`/`.rpx` 定義對齊。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseMultiComponentSpec {
    pub kind: HouseComponentKind,
    pub item_id: u16,
    pub offset: (i32, i32, i8),
    /// 是否註冊至房屋移動碰撞（門扇請保持 `false`，由 [`DoorBlockers`] 維護）
    pub blocks_movement: bool,
    pub closed_item_id: u16,
    pub open_item_id: u16,
    pub open_offset_dx: i32,
    pub open_offset_dy: i32,
    pub locked: bool,
    pub lock_id: u32,
    pub key_id: u16,
    pub name: String,
}

impl HouseMultiComponentSpec {
    /// 建立非門扇元件
    #[must_use]
    pub fn simple(
        kind: HouseComponentKind,
        item_id: u16,
        offset: (i32, i32, i8),
        blocks_movement: bool,
        name: &str,
    ) -> Self {
        Self {
            kind,
            item_id,
            offset,
            blocks_movement,
            closed_item_id: 0,
            open_item_id: 0,
            open_offset_dx: 0,
            open_offset_dy: 0,
            locked: false,
            lock_id: 0,
            key_id: 0,
            name: name.to_string(),
        }
    }

    /// 建立可開關門扇元件
    #[must_use]
    pub fn door(
        closed_item_id: u16,
        open_item_id: u16,
        offset: (i32, i32, i8),
        open_offset: (i32, i32),
        name: &str,
    ) -> Self {
        Self {
            kind: HouseComponentKind::Door,
            item_id: closed_item_id,
            offset,
            blocks_movement: false,
            closed_item_id,
            open_item_id,
            open_offset_dx: open_offset.0,
            open_offset_dy: open_offset.1,
            locked: false,
            lock_id: 0,
            key_id: 0,
            name: name.to_string(),
        }
    }

    /// 轉為持久化紀錄（`serial` 由生成階段填入）
    #[must_use]
    pub fn to_record(&self, serial: u32) -> HouseComponentRecord {
        HouseComponentRecord {
            serial,
            kind: self.kind,
            item_id: self.item_id,
            offset_x: self.offset.0,
            offset_y: self.offset.1,
            offset_z: self.offset.2,
            blocks_movement: self.blocks_movement && self.kind != HouseComponentKind::Door,
            closed_item_id: self.closed_item_id,
            open_item_id: self.open_item_id,
            open_offset_dx: self.open_offset_dx,
            open_offset_dy: self.open_offset_dy,
            is_open: false,
            locked: self.locked,
            lock_id: self.lock_id,
            key_id: self.key_id,
            name: self.name.clone(),
        }
    }
}

/// 單一房屋 Multi 完整定義
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseMultiDefinition {
    pub multi_id: u16,
    pub components: Vec<HouseMultiComponentSpec>,
}

impl HouseMultiDefinition {
    /// 依佔地規格產生預設房屋結構（地板 + 周邊牆體 + 南側門扇 + 門牌）
    ///
    /// `[待確認規格]`：牆體/地板鋪設方式、門扇位置與開門方向目前為暫定基準，
    /// 後續應由 Multi 定義檔載入覆寫。
    #[must_use]
    pub fn default_for(spec: &HouseMultiSpec) -> Self {
        let half_width = spec.half_width.max(0);
        let half_length = spec.half_length.max(0);
        let mut components = Vec::new();

        for dx in -half_width..=half_width {
            for dy in -half_length..=half_length {
                let on_border = dx.abs() == half_width || dy.abs() == half_length;
                if !on_border {
                    components.push(HouseMultiComponentSpec::simple(
                        HouseComponentKind::Floor,
                        DEFAULT_HOUSE_FLOOR_ITEM_ID,
                        (dx, dy, 0),
                        false,
                        "House Floor",
                    ));
                } else if dx == 0 && dy == half_length {
                    // 南側中央保留門扇位置
                } else {
                    components.push(HouseMultiComponentSpec::simple(
                        HouseComponentKind::Wall,
                        DEFAULT_HOUSE_WALL_ITEM_ID,
                        (dx, dy, 0),
                        true,
                        "House Wall",
                    ));
                }
            }
        }

        let (open_door_id, open_dx, open_dy) =
            crate::core::world_door_generator::infer_door_open_spec(DEFAULT_HOUSE_DOOR_CLOSED_ID);
        components.push(HouseMultiComponentSpec::door(
            DEFAULT_HOUSE_DOOR_CLOSED_ID,
            open_door_id,
            (0, half_length, 0),
            (open_dx, open_dy),
            "House Door",
        ));
        components.push(HouseMultiComponentSpec::simple(
            HouseComponentKind::Sign,
            DEFAULT_HOUSE_SIGN_ITEM_ID,
            (0, half_length + 1, 0),
            false,
            "House Sign",
        ));

        Self {
            multi_id: spec.multi_id,
            components,
        }
    }
}

/// 房屋 Multi 定義註冊表（可依 `multi_id` 覆寫預設結構）
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseMultiRegistry {
    pub definitions: HashMap<u16, HouseMultiDefinition>,
}

impl HouseMultiRegistry {
    /// 取得指定 Multi 的生效定義（覆寫優先，否則使用預設生成器）
    #[must_use]
    pub fn definition_for(&self, spec: &HouseMultiSpec) -> HouseMultiDefinition {
        self.definitions
            .get(&spec.multi_id)
            .cloned()
            .unwrap_or_else(|| HouseMultiDefinition::default_for(spec))
    }
}

/// 房屋 Multi 主實體組件
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseComponent {
    pub house_id: u64,
    pub multi_id: u16,
    pub half_width: i32,
    pub half_length: i32,
    pub owner_serial: u32,
    pub owner_account_id: Option<String>,
    pub name: String,
    /// 房屋所有附屬實體（含主實體本身；跨啟動重建後重新填入）
    #[serde(skip)]
    pub entities: Vec<Entity>,
}

/// 房屋附屬元件組件（持久化重建時還原種類與相對偏移）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HousePartComponent {
    pub house_id: u64,
    pub kind: HouseComponentKind,
    pub offset: (i32, i32, i8),
    pub blocks_movement: bool,
}

/// 房屋門牌組件（`[待確認規格]`：門牌資料與權限顯示預留 `T-04-03`）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseSignComponent {
    pub house_id: u64,
    pub owner_serial: u32,
    pub house_name: String,
}

/// 房屋全域註冊表資源
#[derive(Resource, Debug, Default)]
pub struct HouseRegistry {
    houses: HashMap<u64, Entity>,
    house_serial_to_id: HashMap<u32, u64>,
    component_to_house: HashMap<Entity, u64>,
    next_house_id: u64,
}

impl HouseRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            houses: HashMap::new(),
            house_serial_to_id: HashMap::new(),
            component_to_house: HashMap::new(),
            next_house_id: 1,
        }
    }

    fn allocate_house_id(&mut self) -> u64 {
        let id = self.next_house_id.max(1);
        self.next_house_id = id.saturating_add(1);
        id
    }

    fn ensure_next_id_above(&mut self, house_id: u64) {
        if self.next_house_id <= house_id {
            self.next_house_id = house_id.saturating_add(1);
        }
    }

    #[must_use]
    pub fn get_house_entity(&self, house_id: u64) -> Option<Entity> {
        self.houses.get(&house_id).copied()
    }

    #[must_use]
    pub fn get_house_by_serial(&self, serial: u32) -> Option<u64> {
        self.house_serial_to_id.get(&serial).copied()
    }

    #[must_use]
    pub fn get_house_for_component(&self, entity: Entity) -> Option<u64> {
        self.component_to_house.get(&entity).copied()
    }

    #[must_use]
    pub fn house_count(&self) -> usize {
        self.houses.len()
    }

    /// 迭代所有已登記房屋（`house_id`, 主實體）
    pub fn iter_houses(&self) -> impl Iterator<Item = (u64, Entity)> + '_ {
        self.houses
            .iter()
            .map(|(&house_id, &entity)| (house_id, entity))
    }
}

/// 房屋背景持久化資源包裝（供 ECS 內非阻塞派發 SQLite 寫入）
#[derive(Resource, Clone, Debug)]
pub struct HousePersistenceResource(pub SnapshotPersistenceHandle);

/// 生成／重建結果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnedHouse {
    pub house_id: u64,
    pub house_entity: Entity,
    pub house_serial: u32,
    pub component_entities: Vec<Entity>,
    pub footprint_count: usize,
    pub collision_count: usize,
}

/// 房屋生成與重建錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HouseBuildError {
    InvalidRecord,
    EmptyDefinition { multi_id: u16 },
    DuplicateHouseId { house_id: u64 },
    SerialConflict { serial: u32 },
    OverlappingHouse { x: i32, y: i32, house_id: u64 },
}

/// 房屋拆除規則（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseDemolitionConfig {
    /// 是否僅允許房屋擁有者拆除（預設 `true`）
    pub require_owner: bool,
    /// 拆除後是否退還地契（預設 `false`，實際退契規則待規格確認）
    pub refund_deed: bool,
    /// 退還地契物品圖形（`[待確認規格]`）
    pub deed_item_id: u16,
}

impl Default for HouseDemolitionConfig {
    fn default() -> Self {
        Self {
            require_owner: true,
            refund_deed: false,
            deed_item_id: 0x14F0,
        }
    }
}

/// 房屋拆除錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HouseDemolitionError {
    HouseNotFound { house_id: u64 },
    Unauthorized { house_id: u64, actor_serial: u32 },
}

/// 房屋拆除結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HouseDemolitionOutcome {
    pub house_id: u64,
    pub removed_entities: usize,
    pub refunded_deed: Option<Entity>,
}

/// 依 `T-04-01` 驗證結果生成完整房屋實體群、同步碰撞／空間索引並派發持久化
pub fn place_house_from_verified(
    world: &mut World,
    verified: &VerifiedHousePlacement,
    owner_serial: u32,
    owner_account_id: Option<String>,
    house_name: Option<String>,
) -> Result<SpawnedHouse, HouseBuildError> {
    world.init_resource::<HouseRegistry>();
    world.init_resource::<HouseBlockers>();
    world.init_resource::<DoorBlockers>();
    world.init_resource::<HouseMultiRegistry>();
    world.init_resource::<EntityMappingManager>();

    let half_width = verified
        .footprint
        .iter()
        .map(|(x, _)| (x - verified.x).abs())
        .max()
        .unwrap_or(0);
    let half_length = verified
        .footprint
        .iter()
        .map(|(_, y)| (y - verified.y).abs())
        .max()
        .unwrap_or(0);

    if let Some((x, y, existing)) = verified.footprint.iter().find_map(|&(x, y)| {
        world
            .resource::<HouseBlockers>()
            .house_at(x, y, verified.map_id)
            .map(|id| (x, y, id))
    }) {
        return Err(HouseBuildError::OverlappingHouse {
            x,
            y,
            house_id: existing,
        });
    }

    let spec = HouseMultiSpec::new(verified.multi_id, half_width, half_length);
    let definition = world.resource::<HouseMultiRegistry>().definition_for(&spec);
    if definition.components.is_empty() {
        return Err(HouseBuildError::EmptyDefinition {
            multi_id: verified.multi_id,
        });
    }

    let house_id = world.resource_mut::<HouseRegistry>().allocate_house_id();
    let default_name = world
        .get_entity(verified.deed_entity)
        .ok()
        .and_then(|entity| entity.get::<Item>().map(|item| item.name.clone()))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("House 0x{:04X}", verified.multi_id));
    let name = house_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(default_name);

    let record = HouseRecord {
        house_id,
        house_serial: 0,
        multi_id: verified.multi_id,
        half_width,
        half_length,
        map_id: verified.map_id,
        x: verified.x,
        y: verified.y,
        z: verified.z,
        owner_serial,
        owner_account_id,
        name,
        components: definition
            .components
            .iter()
            .map(|component| component.to_record(0))
            .collect(),
        access_list: Vec::new(),
        lockdowns: Vec::new(),
        secures: Vec::new(),
    };

    let spawned = spawn_house_entities(world, &record, false)?;
    broadcast_spawned_house_parts(world, &spawned.component_entities);

    // 僅於生成成功後消耗地契
    let consume_deed = world
        .get_resource::<HousePlacementConfig>()
        .cloned()
        .unwrap_or_default()
        .consume_deed_on_success;
    if consume_deed {
        consume_deed_entity(world, verified.deed_entity);
    }

    if let Some(persisted) = build_house_record_from_world(world, house_id) {
        dispatch_save_house(world, &persisted);
    }

    info!(
        "🏠 房屋生成完成: house_id={}, multi=0x{:04X}, pos=({}, {}, {}), map={}, owner=0x{:08X}, parts={}",
        house_id,
        verified.multi_id,
        verified.x,
        verified.y,
        verified.z,
        verified.map_id,
        owner_serial,
        spawned.component_entities.len()
    );

    Ok(spawned)
}

/// 自 `T-04-01` 預覽確認並直接生成房屋（供網路層接入放置完成流程）
pub fn confirm_and_place_house(
    world: &mut World,
    player: Entity,
    owner_serial: u32,
    owner_account_id: Option<String>,
    house_name: Option<String>,
) -> Result<SpawnedHouse, HousePlacementApplicationError> {
    let verified = confirm_house_placement(world, player)
        .map_err(HousePlacementApplicationError::Placement)?;
    let spawned =
        place_house_from_verified(world, &verified, owner_serial, owner_account_id, house_name)
            .map_err(HousePlacementApplicationError::Build)?;
    let _ = crate::core::ecs::systems::housing::cancel_house_placement(world, player);
    Ok(spawned)
}

/// 房屋放置應用層錯誤（驗證階段或生成階段）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HousePlacementApplicationError {
    Placement(crate::core::ecs::systems::housing::HousePlacementError),
    Build(HouseBuildError),
}

/// 伺服器重啟後自持久化紀錄完整重建房屋與附屬組件
pub fn restore_houses_from_records(
    world: &mut World,
    records: &[HouseRecord],
) -> Result<Vec<SpawnedHouse>, HouseBuildError> {
    world.init_resource::<HouseRegistry>();
    world.init_resource::<HouseBlockers>();
    world.init_resource::<DoorBlockers>();
    world.init_resource::<HouseMultiRegistry>();
    world.init_resource::<EntityMappingManager>();

    let mut restored = Vec::with_capacity(records.len());
    for record in records {
        let mut record = record.clone();
        if record.components.is_empty() {
            let spec = HouseMultiSpec::new(record.multi_id, record.half_width, record.half_length);
            let definition = world.resource::<HouseMultiRegistry>().definition_for(&spec);
            record.components = definition
                .components
                .iter()
                .map(|component| component.to_record(0))
                .collect();
        }
        let spawned = spawn_house_entities(world, &record, true)?;
        restored.push(spawned);
    }

    info!("🏠 已自持久化恢復 {} 棟房屋及其附屬組件", restored.len());
    Ok(restored)
}

fn spawn_house_entities(
    world: &mut World,
    record: &HouseRecord,
    preserve_serials: bool,
) -> Result<SpawnedHouse, HouseBuildError> {
    if world
        .resource::<HouseRegistry>()
        .houses
        .contains_key(&record.house_id)
    {
        return Err(HouseBuildError::DuplicateHouseId {
            house_id: record.house_id,
        });
    }

    if preserve_serials {
        let mapping = world.resource::<EntityMappingManager>();
        let mut seen = HashSet::new();
        for serial in std::iter::once(record.house_serial)
            .chain(record.components.iter().map(|component| component.serial))
        {
            if serial != 0 && (!seen.insert(serial) || mapping.has_serial(serial)) {
                return Err(HouseBuildError::SerialConflict { serial });
            }
        }
    }

    let house_entity = world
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
                0,
            ),
            HouseComponent {
                house_id: record.house_id,
                multi_id: record.multi_id,
                half_width: record.half_width,
                half_length: record.half_length,
                owner_serial: record.owner_serial,
                owner_account_id: record.owner_account_id.clone(),
                name: record.name.clone(),
                entities: Vec::new(),
            },
            HouseAccessComponent::from_entries(&record.access_list),
            HouseItemLockComponent::from_records(&record.lockdowns, &record.secures),
        ))
        .id();

    let house_serial = register_entity_serial(
        world,
        house_entity,
        preserve_serials.then_some(record.house_serial),
    );

    let mut component_entities = Vec::with_capacity(record.components.len() + 1);
    let mut collision_tiles = Vec::new();
    let mut door_tiles = Vec::new();

    for component in &record.components {
        let x = record.x.saturating_add(component.offset_x);
        let y = record.y.saturating_add(component.offset_y);
        let z = record.z.saturating_add(component.offset_z);
        let item_id = if component.kind == HouseComponentKind::Door
            && component.is_open
            && component.open_item_id != 0
        {
            component.open_item_id
        } else {
            component.item_id
        };

        let mut entity = world.spawn((
            Item {
                item_id,
                name: component.name.clone(),
                movable: false,
                ..Item::default()
            },
            Transform::new(
                Vec3::new(x as f32, y as f32, f32::from(z)),
                record.map_id,
                0,
            ),
            ItemLocation::Ground,
            NetworkSync::default(),
            HousePartComponent {
                house_id: record.house_id,
                kind: component.kind,
                offset: (component.offset_x, component.offset_y, component.offset_z),
                blocks_movement: component.blocks_movement,
            },
        ));

        match component.kind {
            HouseComponentKind::Door => {
                entity.insert(DoorComponent {
                    closed_id: component.closed_item_id,
                    open_id: component.open_item_id,
                    open_offset_dx: component.open_offset_dx,
                    open_offset_dy: component.open_offset_dy,
                    is_open: component.is_open,
                    locked: component.locked,
                    lock_id: component.lock_id,
                    key_id: component.key_id,
                    auto_close_at: None,
                });
                entity.insert(HouseDoorLink {
                    house_id: record.house_id,
                });
                if !component.is_open
                    || component.open_offset_dx != 0
                    || component.open_offset_dy != 0
                {
                    door_tiles.push((x, y));
                }
            }
            HouseComponentKind::Sign => {
                entity.insert(HouseSignComponent {
                    house_id: record.house_id,
                    owner_serial: record.owner_serial,
                    house_name: record.name.clone(),
                });
            }
            HouseComponentKind::Floor | HouseComponentKind::Wall | HouseComponentKind::Fixture => {}
        }
        let entity = entity.id();

        if component.blocks_movement && component.kind != HouseComponentKind::Door {
            collision_tiles.push((x, y));
        }

        let serial =
            register_entity_serial(world, entity, preserve_serials.then_some(component.serial));
        let _ = serial;
        component_entities.push(entity);
    }

    if let Some(mut house) = world.get_mut::<HouseComponent>(house_entity) {
        house.entities = std::iter::once(house_entity)
            .chain(component_entities.iter().copied())
            .collect();
    }

    // 註冊至 SpatialIndex（若存在）
    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        let mut grid = spatial.grid_mut();
        for entity in std::iter::once(house_entity).chain(component_entities.iter().copied()) {
            if let Some(transform) = world.get::<Transform>(entity) {
                grid.insert(entity, transform.position_2d());
            }
        }
    }

    if let Some(mut blockers) = world.get_resource_mut::<DoorBlockers>() {
        for (x, y) in &door_tiles {
            blockers.set_blocked(*x, *y, record.map_id, true);
        }
    }

    let spec = HouseMultiSpec::new(record.multi_id, record.half_width, record.half_length);
    let footprint = spec.footprint_tiles(record.x, record.y);
    let footprint_count = footprint.len();
    let collision_count = collision_tiles.len();
    {
        let mut blockers = world.resource_mut::<HouseBlockers>();
        blockers.register_footprint(record.house_id, record.map_id, &footprint);
        blockers.register_collision(record.house_id, record.map_id, &collision_tiles);
    }

    {
        let mut registry = world.resource_mut::<HouseRegistry>();
        registry.ensure_next_id_above(record.house_id);
        registry.houses.insert(record.house_id, house_entity);
        if house_serial != 0 {
            registry
                .house_serial_to_id
                .insert(house_serial, record.house_id);
        }
        registry
            .component_to_house
            .insert(house_entity, record.house_id);
        for entity in &component_entities {
            registry.component_to_house.insert(*entity, record.house_id);
        }
    }

    // `T-04-04`：若 Lockdown／Secure 物品已載入世界，重新掛載狀態組件。
    let (lockdown_entities, secure_entities) = {
        let mapping = world.get_resource::<EntityMappingManager>();
        let lockdowns: Vec<(u32, Entity)> = record
            .lockdowns
            .iter()
            .filter_map(|entry| {
                mapping
                    .and_then(|mapping| mapping.get_entity(entry.serial))
                    .map(|entity| (entry.locked_by, entity))
            })
            .collect();
        let secures: Vec<(u32, Entity)> = record
            .secures
            .iter()
            .filter_map(|entry| {
                mapping
                    .and_then(|mapping| mapping.get_entity(entry.serial))
                    .map(|entity| (entry.owner_serial, entity))
            })
            .collect();
        (lockdowns, secures)
    };
    for (locked_by, item_entity) in lockdown_entities {
        world
            .entity_mut(item_entity)
            .insert(HouseLockdownComponent {
                house_id: record.house_id,
                locked_by,
                original_movable: true,
            });
        if let Some(mut item) = world.get_mut::<Item>(item_entity) {
            item.movable = false;
        }
    }
    for (owner_serial, container_entity) in secure_entities {
        world
            .entity_mut(container_entity)
            .insert(HouseSecureComponent {
                house_id: record.house_id,
                owner_serial,
            });
    }

    Ok(SpawnedHouse {
        house_id: record.house_id,
        house_entity,
        house_serial,
        component_entities,
        footprint_count,
        collision_count,
    })
}

fn register_entity_serial(world: &mut World, entity: Entity, preferred_serial: Option<u32>) -> u32 {
    let serial = {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        // 舊存檔可能把物品序列號存在 Mobile 區間，沿用會讓客戶端誤判為 Mobile
        match preferred_serial.filter(|&s| (0x4000_0000..0x8000_0000).contains(&s)) {
            Some(serial) if mapping.register_entity_with_serial(entity, serial) => serial,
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

/// 房屋放置後向 AOI 內在線玩家補送附屬元件（含門扇與門牌）之 `WorldItem (0x1A)` 封包
fn broadcast_spawned_house_parts(world: &mut World, component_entities: &[Entity]) {
    if world.get_resource::<EcsNetworkBridge>().is_none() {
        return;
    }

    let items_to_send: Vec<(u32, u8, i32, i32, UoPacket)> = {
        let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
            return;
        };
        component_entities
            .iter()
            .filter_map(|&entity| {
                let serial = mapping.get_serial(entity)?;
                let item = world.get::<Item>(entity)?;
                let tf = world.get::<Transform>(entity)?;
                let loc = world.get::<ItemLocation>(entity)?;
                if *loc != ItemLocation::Ground {
                    return None;
                }
                let x = tf.position.x.round() as i32;
                let y = tf.position.y.round() as i32;
                let z = tf
                    .position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
                Some((
                    serial,
                    tf.map_id,
                    x,
                    y,
                    world_item_packet(serial, item, x, y, z),
                ))
            })
            .collect()
    };

    if items_to_send.is_empty() {
        return;
    }

    let players: Vec<(SessionId, u8, i32, i32)> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .map(|(tf, link)| {
                (
                    link.session_id,
                    tf.map_id,
                    tf.position.x.round() as i32,
                    tf.position.y.round() as i32,
                )
            })
            .collect()
    };

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };

    for (serial, map_id, ix, iy, packet) in items_to_send {
        for &(sid, p_map, px, py) in &players {
            if p_map == map_id
                && is_within_aoi(ix, iy, px, py, DEFAULT_AOI_VIEW_RADIUS)
                && bridge
                    .send_event(sid, EcsToNetEvent::SendPacket(packet.clone()))
                    .is_ok()
                && let Some(entry) = bridge.session_entry_mut(sid)
            {
                entry.visible_items.insert(serial);
            }
        }
    }
}

/// 拆除房屋前向 AOI 內在線玩家廣播 `DeleteObject (0x1D)` 清除附屬元件
fn broadcast_despawned_house_parts(world: &mut World, entities: &[Entity]) {
    if world.get_resource::<EcsNetworkBridge>().is_none() {
        return;
    }

    let items_to_remove: Vec<(u32, u8, i32, i32)> = {
        let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
            return;
        };
        entities
            .iter()
            .filter_map(|&entity| {
                let serial = mapping.get_serial(entity)?;
                let tf = world.get::<Transform>(entity)?;
                let loc = world.get::<ItemLocation>(entity)?;
                if *loc != ItemLocation::Ground {
                    return None;
                }
                Some((
                    serial,
                    tf.map_id,
                    tf.position.x.round() as i32,
                    tf.position.y.round() as i32,
                ))
            })
            .collect()
    };

    if items_to_remove.is_empty() {
        return;
    }

    let players: Vec<(SessionId, u8, i32, i32)> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .map(|(tf, link)| {
                (
                    link.session_id,
                    tf.map_id,
                    tf.position.x.round() as i32,
                    tf.position.y.round() as i32,
                )
            })
            .collect()
    };

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };

    for (serial, map_id, ix, iy) in items_to_remove {
        for &(sid, p_map, px, py) in &players {
            if p_map == map_id && is_within_aoi(ix, iy, px, py, DEFAULT_AOI_VIEW_RADIUS) {
                let _ = bridge.send_event(
                    sid,
                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                );
                if let Some(entry) = bridge.session_entry_mut(sid) {
                    entry.visible_items.remove(&serial);
                }
            }
        }
    }
}

/// 自 ECS 世界擷取指定房屋的完整持久化快照 [`HouseRecord`]
#[must_use]
pub fn build_house_record_from_world(world: &World, house_id: u64) -> Option<HouseRecord> {
    let registry = world.get_resource::<HouseRegistry>()?;
    let house_entity = registry.get_house_entity(house_id)?;
    let house_ref = world.get_entity(house_entity).ok()?;
    let house = house_ref.get::<HouseComponent>()?;
    let transform = house_ref.get::<Transform>()?;
    let house_serial = house_ref
        .get::<NetworkSerial>()
        .map(|serial| serial.serial)
        .unwrap_or(0);

    let mut components = Vec::new();
    for entity in house
        .entities
        .iter()
        .copied()
        .filter(|entity| *entity != house_entity)
    {
        let Ok(entity_ref) = world.get_entity(entity) else {
            continue;
        };
        let (Some(part), Some(item), Some(_transform)) = (
            entity_ref.get::<HousePartComponent>(),
            entity_ref.get::<Item>(),
            entity_ref.get::<Transform>(),
        ) else {
            continue;
        };
        let serial = entity_ref
            .get::<NetworkSerial>()
            .map(|value| value.serial)
            .unwrap_or(0);

        let mut record = HouseComponentRecord::simple(
            serial,
            part.kind,
            item.item_id,
            part.offset,
            part.blocks_movement,
            &item.name,
        );

        if part.kind == HouseComponentKind::Door
            && let Some(door) = entity_ref.get::<DoorComponent>()
        {
            record.closed_item_id = door.closed_id;
            record.open_item_id = door.open_id;
            record.open_offset_dx = door.open_offset_dx;
            record.open_offset_dy = door.open_offset_dy;
            record.is_open = door.is_open;
            record.locked = door.locked;
            record.lock_id = door.lock_id;
            record.key_id = door.key_id;
        }

        components.push(record);
    }
    components.sort_by_key(|component| (component.kind.as_code(), component.serial));

    let access_list = house_ref
        .get::<HouseAccessComponent>()
        .map(HouseAccessComponent::to_entries)
        .unwrap_or_default();
    let (lockdowns, secures) = house_ref
        .get::<HouseItemLockComponent>()
        .map(|locks| (locks.lockdowns.clone(), locks.secures.clone()))
        .unwrap_or_default();

    Some(HouseRecord {
        house_id,
        house_serial,
        multi_id: house.multi_id,
        half_width: house.half_width,
        half_length: house.half_length,
        map_id: transform.map_id,
        x: transform.position.x.round() as i32,
        y: transform.position.y.round() as i32,
        z: transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
        owner_serial: house.owner_serial,
        owner_account_id: house.owner_account_id.clone(),
        name: house.name.clone(),
        components,
        access_list,
        lockdowns,
        secures,
    })
}

fn dispatch_save_house(world: &World, record: &HouseRecord) {
    let handle = world
        .get_resource::<HousePersistenceResource>()
        .map(|resource| &resource.0)
        .or_else(|| {
            world
                .get_resource::<PersistenceSystem>()
                .and_then(|system| system.snapshot_worker.as_ref())
        });

    if let Some(worker) = handle {
        if let Err(error) = worker.try_send_house(record) {
            warn!("房屋 {} 背景持久化派發失敗: {}", record.house_id, error);
        } else {
            debug!("房屋 {} 已派發至背景持久化佇列", record.house_id);
        }
    }
}

/// 重新擷取指定房屋快照並派發背景持久化（供 `T-04-03` 授權名單變更使用）
pub fn persist_house(world: &World, house_id: u64) {
    if let Some(record) = build_house_record_from_world(world, house_id) {
        dispatch_save_house(world, &record);
    }
}

/// 移除指定房屋（含附屬組件、門扇阻擋、房屋碰撞、空間索引與持久化）
pub fn despawn_house(world: &mut World, house_id: u64) -> bool {
    let Some(house_entity) = world
        .get_resource::<HouseRegistry>()
        .and_then(|registry| registry.get_house_entity(house_id))
    else {
        return false;
    };

    let entities = world
        .get_entity(house_entity)
        .ok()
        .and_then(|entity| entity.get::<HouseComponent>())
        .map(|component| component.entities.clone())
        .unwrap_or_else(|| vec![house_entity]);

    broadcast_despawned_house_parts(world, &entities);

    for entity in &entities {
        let door_tile = world
            .get::<Transform>(*entity)
            .filter(|_| world.get::<DoorComponent>(*entity).is_some())
            .map(|transform| {
                (
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                    transform.map_id,
                )
            });
        if let Some((tile_x, tile_y, map_id)) = door_tile
            && let Some(mut blockers) = world.get_resource_mut::<DoorBlockers>()
        {
            blockers.set_blocked(tile_x, tile_y, map_id, false);
        }
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(*entity);
        }
        if let Some(spatial) = world.get_resource::<SpatialIndex>() {
            spatial.grid_mut().remove(*entity);
        }
    }

    if let Some(mut registry) = world.get_resource_mut::<HouseRegistry>() {
        registry.houses.remove(&house_id);
        registry.house_serial_to_id.retain(|_, id| *id != house_id);
        for entity in &entities {
            registry.component_to_house.remove(entity);
        }
    }
    if let Some(mut blockers) = world.get_resource_mut::<HouseBlockers>() {
        blockers.unregister_house(house_id);
    }

    for entity in entities {
        world.despawn(entity);
    }

    let handle = world
        .get_resource::<HousePersistenceResource>()
        .map(|resource| &resource.0)
        .or_else(|| {
            world
                .get_resource::<PersistenceSystem>()
                .and_then(|system| system.snapshot_worker.as_ref())
        });
    if let Some(worker) = handle {
        let _ = worker.try_delete_house(house_id);
    }

    true
}

/// 拆除房屋：權限檢核、完整清理並依設定退還地契（`[待確認規格]`）
pub fn demolish_house(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
) -> Result<HouseDemolitionOutcome, HouseDemolitionError> {
    let Some(house_entity) = world
        .get_resource::<HouseRegistry>()
        .and_then(|registry| registry.get_house_entity(house_id))
    else {
        return Err(HouseDemolitionError::HouseNotFound { house_id });
    };

    let (owner_serial, multi_id, half_width, half_length, map_id, x, y, z) = {
        let Ok(entity) = world.get_entity(house_entity) else {
            return Err(HouseDemolitionError::HouseNotFound { house_id });
        };
        let Some(house) = entity.get::<HouseComponent>() else {
            return Err(HouseDemolitionError::HouseNotFound { house_id });
        };
        let Some(transform) = entity.get::<Transform>() else {
            return Err(HouseDemolitionError::HouseNotFound { house_id });
        };
        (
            house.owner_serial,
            house.multi_id,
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
        )
    };

    let config = world
        .get_resource::<HouseDemolitionConfig>()
        .cloned()
        .unwrap_or_default();
    if config.require_owner && owner_serial != actor_serial {
        return Err(HouseDemolitionError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    let removed_entities = world
        .get::<HouseComponent>(house_entity)
        .map(|component| component.entities.len())
        .unwrap_or(1);

    if !despawn_house(world, house_id) {
        return Err(HouseDemolitionError::HouseNotFound { house_id });
    }

    let refunded_deed = if config.refund_deed {
        world.init_resource::<EntityMappingManager>();
        let deed = world
            .spawn((
                Item {
                    item_id: config.deed_item_id,
                    name: "House Deed".to_string(),
                    movable: true,
                    ..Item::default()
                },
                Transform::new(Vec3::new(x as f32, y as f32, f32::from(z)), map_id, 0),
                HouseDeedComponent {
                    spec: HouseMultiSpec::new(multi_id, half_width, half_length),
                    bound_owner_serial: Some(owner_serial),
                },
            ))
            .id();
        register_entity_serial(world, deed, None);
        if let Some(spatial) = world.get_resource::<SpatialIndex>() {
            spatial.grid_mut().insert(deed, (x as f32, y as f32));
        }
        Some(deed)
    } else {
        None
    };

    info!(
        "🏚️ 房屋拆除完成: house_id={}, actor=0x{:08X}, removed={}, refund={}",
        house_id,
        actor_serial,
        removed_entities,
        refunded_deed.is_some()
    );

    Ok(HouseDemolitionOutcome {
        house_id,
        removed_entities,
        refunded_deed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
    use crate::core::ecs::systems::region_notice::RegionRegistryResource;
    use crate::core::region::{
        MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind,
        RegionRegistry, RegionRules,
    };

    const MAP_W: u16 = 96;
    const MAP_H: u16 = 96;
    const CENTER: i32 = 40;
    const SPEC_HALF: i32 = 3;

    fn build_world() -> World {
        let mut world = World::new();
        let mem = MemoryTerrain::new().with_flat_map(0, MAP_W, MAP_H, 0);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("housing").expect("區域 ID 應合法"),
                    "Housing",
                    RegionMapFacet::Felucca,
                    RegionKind::HousingAllowed,
                    10,
                    vec![MapBounds::new(0, 0, MAP_W - 1, MAP_H - 1).expect("邊界應合法")],
                    RegionRules::default_for_kind(RegionKind::HousingAllowed),
                )
                .expect("區域定義應合法"),
            )
            .expect("區域註冊應成功");
        world.insert_resource(RegionRegistryResource(registry));
        world.insert_resource(HousePlacementConfig::default());
        world.insert_resource(HouseBlockers::default());
        world.insert_resource(DoorBlockers::default());
        world.insert_resource(HouseMultiRegistry::default());
        world.insert_resource(HouseDemolitionConfig {
            refund_deed: true,
            ..HouseDemolitionConfig::default()
        });
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<HouseRegistry>();
        world
    }

    fn spawn_deed(world: &mut World) -> Entity {
        let deed = world
            .spawn((
                Item {
                    item_id: 0x14F0,
                    name: "House Deed".to_string(),
                    amount: 1,
                    ..Item::default()
                },
                HouseDeedComponent {
                    spec: HouseMultiSpec::new(0x015E, SPEC_HALF, SPEC_HALF),
                    bound_owner_serial: Some(1),
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(deed);
        deed
    }

    fn spawn_player(world: &mut World) -> Entity {
        world
            .spawn((
                crate::core::ecs::components::Player {
                    player_id: 1,
                    ..Default::default()
                },
                Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            ))
            .id()
    }

    fn verified_for(world: &mut World, player: Entity, deed: Entity) -> VerifiedHousePlacement {
        let preview =
            crate::core::ecs::systems::housing::begin_house_placement(world, player, deed)
                .expect("應啟動放置預覽");
        assert!(preview.valid, "測試地形應可放置：{preview:?}");
        confirm_house_placement(world, player).expect("應可確認放置")
    }

    fn place_test_house(world: &mut World) -> (SpawnedHouse, Entity) {
        let player = spawn_player(world);
        let deed = spawn_deed(world);
        let verified = verified_for(world, player, deed);
        let spawned = place_house_from_verified(
            world,
            &verified,
            1,
            Some("owner".to_string()),
            Some("Test House".to_string()),
        )
        .expect("應生成房屋");
        (spawned, player)
    }

    #[test]
    fn place_house_generates_parts_registers_collision_and_spatial_index() {
        let mut world = build_world();
        world.insert_resource(SpatialIndex::new(10.0));
        let (spawned, _player) = place_test_house(&mut world);

        assert!(spawned.component_entities.len() > 10);
        assert!(world.resource::<HouseRegistry>().house_count() == 1);
        assert!(
            world
                .resource::<HouseRegistry>()
                .get_house_entity(spawned.house_id)
                .is_some()
        );
        assert!(
            world
                .resource::<HouseBlockers>()
                .house_at(CENTER, CENTER, 0)
                .is_some()
        );
        // 南側中央門扇位置不應被牆體碰撞阻擋（改由 DoorBlockers 維護）
        assert!(
            !world
                .resource::<HouseBlockers>()
                .is_blocked(CENTER, CENTER + SPEC_HALF, 0)
        );
        // 角落牆體應阻擋移動
        assert!(world.resource::<HouseBlockers>().is_blocked(
            CENTER + SPEC_HALF,
            CENTER + SPEC_HALF,
            0
        ));

        let spatial = world.resource::<SpatialIndex>();
        assert!(spatial.grid().contains(spawned.house_entity));
        for entity in &spawned.component_entities {
            assert!(spatial.grid().contains(*entity), "附屬實體應註冊空間索引");
        }
    }

    #[test]
    fn house_door_toggle_switches_door_blocker() {
        let mut world = build_world();
        let (spawned, _player) = place_test_house(&mut world);

        let door = spawned
            .component_entities
            .iter()
            .copied()
            .find(|entity| world.get::<DoorComponent>(*entity).is_some())
            .expect("房屋應生成門扇");
        let door_transform = world.get::<Transform>(door).cloned().expect("門扇應有座標");
        let closed_x = door_transform.position.x.round() as i32;
        let closed_y = door_transform.position.y.round() as i32;
        assert!(
            world
                .resource::<DoorBlockers>()
                .is_blocked(closed_x, closed_y, 0),
            "關閉門扇應註冊阻擋"
        );

        let opened = crate::core::ecs::systems::world_objects::toggle_door(
            &mut world,
            Some(_player),
            door,
            std::time::Instant::now(),
        )
        .expect("門扇應可開啟");
        assert!(opened);
        assert!(
            !world
                .resource::<DoorBlockers>()
                .is_blocked(closed_x, closed_y, 0),
            "開門後原格阻擋應清除"
        );
    }

    #[test]
    fn persist_and_restore_rebuilds_house_and_blockers() {
        let mut world = build_world();
        let (spawned, _player) = place_test_house(&mut world);
        let record = build_house_record_from_world(&world, spawned.house_id).expect("應可建立快照");
        let mut pending = record.clone();
        pending.house_serial = 0;
        for component in &mut pending.components {
            component.serial = 0;
        }

        let dir = tempfile::tempdir().expect("建立臨時目錄");
        let store = crate::persistence::SqliteHouseStore::open(dir.path().join("houses.db"))
            .expect("開啟房屋儲存");
        store.save_house(&record).expect("儲存房屋");
        let loaded = store.load_houses().expect("載入房屋");
        assert_eq!(loaded.len(), 1);

        let mut restored_world = build_world();
        let restored =
            restore_houses_from_records(&mut restored_world, &loaded).expect("應可自紀錄重建");
        assert_eq!(restored.len(), 1);
        assert_eq!(
            restored[0].component_entities.len(),
            spawned.component_entities.len()
        );
        assert!(
            restored_world
                .resource::<HouseBlockers>()
                .house_at(CENTER, CENTER, 0)
                .is_some()
        );
        assert!(restored_world.resource::<HouseBlockers>().is_blocked(
            CENTER + SPEC_HALF,
            CENTER + SPEC_HALF,
            0
        ));
        let restored_record = build_house_record_from_world(&restored_world, restored[0].house_id)
            .expect("重建後應可再次快照");
        assert_eq!(restored_record.components.len(), record.components.len());
    }

    #[test]
    fn demolish_removes_entities_blockers_and_refunds_deed() {
        let mut world = build_world();
        let (spawned, _player) = place_test_house(&mut world);
        let door = spawned
            .component_entities
            .iter()
            .copied()
            .find(|entity| world.get::<DoorComponent>(*entity).is_some())
            .expect("房屋應生成門扇");
        let door_tile = world
            .get::<Transform>(door)
            .map(|transform| {
                (
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                )
            })
            .expect("門扇應有座標");

        let outcome = demolish_house(&mut world, spawned.house_id, 1).expect("拆除應成功");
        assert_eq!(
            outcome.removed_entities,
            spawned.component_entities.len() + 1
        );
        assert!(outcome.refunded_deed.is_some(), "設定退契時應生成地契");
        assert!(world.get::<HouseComponent>(spawned.house_entity).is_none());
        for entity in &spawned.component_entities {
            assert!(world.get::<HousePartComponent>(*entity).is_none());
        }
        assert!(
            world
                .resource::<HouseBlockers>()
                .house_at(CENTER, CENTER, 0)
                .is_none()
        );
        assert!(!world.resource::<HouseBlockers>().is_blocked(
            CENTER + SPEC_HALF,
            CENTER + SPEC_HALF,
            0
        ));
        assert!(
            !world
                .resource::<DoorBlockers>()
                .is_blocked(door_tile.0, door_tile.1, 0)
        );
        assert!(world.resource::<HouseRegistry>().house_count() == 0);
    }

    #[test]
    fn demolish_rejects_non_owner() {
        let mut world = build_world();
        let (spawned, _player) = place_test_house(&mut world);
        let error =
            demolish_house(&mut world, spawned.house_id, 999).expect_err("非擁有者應被拒絕");
        assert!(matches!(
            error,
            HouseDemolitionError::Unauthorized { house_id, .. } if house_id == spawned.house_id
        ));
        assert!(world.resource::<HouseRegistry>().house_count() == 1);
    }

    #[test]
    fn restore_rejects_duplicate_serial() {
        let mut world = build_world();
        let (spawned, _player) = place_test_house(&mut world);
        let record = build_house_record_from_world(&world, spawned.house_id).expect("應可建立快照");

        let mut other = record.clone();
        other.house_id = record.house_id + 100;
        let error =
            restore_houses_from_records(&mut world, &[other]).expect_err("序列號衝突應拒絕");
        assert!(matches!(error, HouseBuildError::SerialConflict { .. }));
    }

    #[test]
    fn house_door_has_ground_location_and_syncs_via_aoi() {
        use crate::core::item_network::send_visible_ground_items;
        use crate::core::network_bridge::create_network_bridge;

        let mut world = build_world();
        let (_sender, mut bridge) = create_network_bridge(64, 64);
        let sid = SessionId(1);
        let (out_tx, mut rx) = tokio::sync::mpsc::channel(64);
        let addr = "127.0.0.1:2593".parse().expect("valid socket addr");
        bridge.register_session(sid, addr, out_tx);
        world.insert_resource(bridge);

        let (spawned, player) = place_test_house(&mut world);
        world.entity_mut(player).insert(SessionLink {
            session_id: sid,
            player_serial: 100,
            persistent_entity_id: 1,
        });

        let door = spawned
            .component_entities
            .iter()
            .copied()
            .find(|e| world.get::<DoorComponent>(*e).is_some())
            .expect("應生成房屋門扇");
        assert_eq!(
            world.get::<ItemLocation>(door),
            Some(&ItemLocation::Ground),
            "房屋門扇必須掛載 ItemLocation::Ground 才會進入 AOI 同步"
        );

        let door_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(door)
            .expect("門扇應已註冊序列號");

        // 驗證登入時 send_visible_ground_items 會補送房屋門扇 WorldItem (0x1A)
        send_visible_ground_items(&mut world, sid, CENTER as u16, CENTER as u16, 0);
        let mut saw_door_world_item = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::WorldItem { serial, .. }) = ev
                && serial == door_serial
            {
                saw_door_world_item = true;
            }
        }
        assert!(
            saw_door_world_item,
            "玩家進入視野時應收到房屋門扇 WorldItem (0x1A)"
        );

        // 驗證拆屋時會廣播 DeleteObject (0x1D)
        let owner_serial = world
            .get::<HouseComponent>(spawned.house_entity)
            .expect("應存在房屋組件")
            .owner_serial;
        let _ = demolish_house(&mut world, spawned.house_id, owner_serial).expect("應可拆除房屋");
        let mut saw_door_delete = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }) = ev
                && serial == door_serial
            {
                saw_door_delete = true;
            }
        }
        assert!(
            saw_door_delete,
            "拆除房屋時應對 AOI 內玩家廣播刪除門扇 DeleteObject (0x1D)"
        );
    }
}
