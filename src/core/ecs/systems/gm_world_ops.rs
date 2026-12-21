//! GM 世界實體操作服務（`GM-12` ~ `GM-15`）。
//!
//! 本模組僅包含「純世界操作」：生成／刪除／掃除／座標微調／染色／翻面，
//! 指令解析、權限校驗與稽核留在 [`super::gm`]。
//!
//! 生成物品沿用既有 [`crate::core::item_network::spawn_ground_item`]（`0x1A` 廣播、
//! Item 序列號區間），生物則以 `0x78 DrawObject` + `0x77 UpdateMobile` 同步；
//! 所有寫入皆以 `EntityMappingManager` 配發唯一 Serial，並以背景快照管線非阻塞持久化。

use bevy_ecs::prelude::*;
use glam::Vec3;
use tracing::{debug, trace};

use crate::core::ecs::components::{Item, Mobile, NetworkSync, Player, Tag, Transform};
use crate::core::ecs::systems::combat::{CombatState, CombatStats, Combatant};
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::spawner::{SpawnEntityKind, SpawnerComponent};
use crate::core::ecs::systems::world_objects::DoorComponent;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    ItemLocation, is_gold_item_id, refresh_ground_item_in_aoi, spawn_ground_item,
};
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance,
    broadcast_body_mod, is_within_aoi, sync_unseen_mobile_to_aoi,
};
use crate::core::world_door_generator::flip_door_spec;
use crate::network::codec::UoPacket;

/// `[add` 解析後的生成規格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnSpec {
    /// 地面物品
    Item {
        item_id: u16,
        amount: u16,
        hue: u16,
        name: String,
    },
    /// NPC／怪物
    Mobile {
        body_id: u16,
        hue: u16,
        name: String,
    },
}

/// 生成結果（實體 + 已配發的唯一 Serial）。
#[derive(Debug, Clone, Copy)]
pub struct SpawnResult {
    pub entity: Entity,
    pub serial: u32,
}

/// 座標微調軸向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinateAxis {
    X,
    Y,
    Z,
}

impl CoordinateAxis {
    /// 由 `x` / `y` / `z` 參數解析軸向。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            "z" => Some(Self::Z),
            _ => None,
        }
    }

    /// 繁中軸向名稱。
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
        }
    }
}

/// 解析 `0x` 前綴十六進位或十進位的 `u16`。
fn parse_u16_token(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    }
}

/// 常見範本物品的預設名稱（僅影響 OPL／稽核顯示）。
fn default_item_name(item_id: u16) -> String {
    match item_id {
        0x0EED => "金幣".to_string(),
        0x0F3F => "箭矢".to_string(),
        0x0F39 | 0x0F3A => "鏟子".to_string(),
        0x0E85 | 0x0E86 => "十字鎬".to_string(),
        _ => format!("item_{item_id:04X}"),
    }
}

/// 由刷怪點條目比對範本名稱（先精確、再包含），回傳第一個符合的條目。
fn find_spawn_template(
    world: &mut World,
    needle: &str,
) -> Option<(SpawnEntityKind, u16, u16, String, u16)> {
    let needle = needle.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }

    let mut query = world.query::<&SpawnerComponent>();
    let mut fuzzy: Option<(SpawnEntityKind, u16, u16, String, u16)> = None;
    for component in query.iter(world) {
        for entry in &component.entries {
            let name_lower = entry.name.to_ascii_lowercase();
            let resolved = match entry.kind {
                SpawnEntityKind::Creature => (
                    entry.kind,
                    entry.body_id,
                    entry.hue,
                    entry.name.clone(),
                    entry.amount,
                ),
                SpawnEntityKind::ResourceNode => (
                    entry.kind,
                    entry.item_id,
                    entry.hue,
                    entry.name.clone(),
                    entry.amount,
                ),
            };
            if name_lower == needle {
                return Some(resolved);
            }
            if fuzzy.is_none() && name_lower.contains(&needle) {
                fuzzy = Some(resolved);
            }
        }
    }
    fuzzy
}

/// 解析 `[add` 的目標描述（數字 ItemID／BodyID，或刷怪點範本名稱）。
///
/// 數字未加 `item:`／`npc:` 前綴時以 `0x03FF` 為分界（`[待確認規格]`：
/// 低於此值視為 Mobile BodyID，其餘視為 ItemID）。
pub fn resolve_spawn_spec(
    world: &mut World,
    raw: &str,
    amount: Option<u16>,
) -> Result<SpawnSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("缺少範本名稱或 ItemID／BodyID".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    for (prefix, is_mobile) in [("npc:", true), ("mob:", true), ("item:", false)] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let id = parse_u16_token(rest)
                .ok_or_else(|| format!("{prefix} 後必須為 0~65535 的整數：{rest}"))?;
            return build_numeric_spec(id, is_mobile, amount);
        }
    }

    if let Some(id) = parse_u16_token(trimmed) {
        return build_numeric_spec(id, id <= 0x03FF, amount);
    }

    let Some((kind, graphic, hue, name, template_amount)) = find_spawn_template(world, trimmed)
    else {
        return Err(format!(
            "找不到範本或無效的 ItemID／BodyID：{trimmed}（可用 item:<ID> 或 npc:<ID> 指定）"
        ));
    };

    match kind {
        SpawnEntityKind::Creature => Ok(SpawnSpec::Mobile {
            body_id: graphic,
            hue,
            name,
        }),
        SpawnEntityKind::ResourceNode => Ok(SpawnSpec::Item {
            item_id: graphic,
            amount: amount.unwrap_or(template_amount).max(1),
            hue,
            name,
        }),
    }
}

fn build_numeric_spec(id: u16, is_mobile: bool, amount: Option<u16>) -> Result<SpawnSpec, String> {
    if id == 0 {
        return Err("ItemID／BodyID 不可為 0".to_string());
    }
    if is_mobile {
        Ok(SpawnSpec::Mobile {
            body_id: id,
            hue: 0,
            name: format!("GM_{id:04X}"),
        })
    } else {
        Ok(SpawnSpec::Item {
            item_id: id,
            amount: amount.unwrap_or(1).max(1),
            hue: 0,
            name: default_item_name(id),
        })
    }
}

/// 依規格於指定座標生成實體（物品 `0x1A`、生物 `0x78` + `0x77`）。
pub fn spawn_from_spec(
    world: &mut World,
    spec: &SpawnSpec,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
) -> Result<SpawnResult, String> {
    match spec {
        SpawnSpec::Item {
            item_id,
            amount,
            hue,
            name,
        } => spawn_item_at(world, *item_id, *amount, *hue, name, x, y, z, map_id),
        SpawnSpec::Mobile { body_id, hue, name } => {
            spawn_mobile_at(world, *body_id, *hue, name, x, y, z, map_id)
        }
    }
}

/// 生成地面物品並納入持久化。
#[allow(clippy::too_many_arguments)]
pub fn spawn_item_at(
    world: &mut World,
    item_id: u16,
    amount: u16,
    hue: u16,
    name: &str,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
) -> Result<SpawnResult, String> {
    if item_id == 0 {
        return Err("ItemID 不可為 0".to_string());
    }
    let mut item = Item::new(item_id, name);
    item.amount = amount.max(1);
    item.color = hue;
    item.movable = true;
    item.stackable = is_gold_item_id(item_id);

    let Some((entity, serial)) = spawn_ground_item(world, item, x, y, z, map_id) else {
        return Err("缺少 EntityMappingManager，無法配發物品 Serial".to_string());
    };
    crate::core::item_network::sync_item_entity_defaults(world, entity, None);
    world.entity_mut(entity).insert(NetworkSerial::new(serial));
    persist_entity_async(world, entity);
    Ok(SpawnResult { entity, serial })
}

/// 生成 NPC／怪物並納入持久化。
#[allow(clippy::too_many_arguments)]
pub fn spawn_mobile_at(
    world: &mut World,
    body_id: u16,
    hue: u16,
    name: &str,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
) -> Result<SpawnResult, String> {
    if body_id == 0 {
        return Err("BodyID 不可為 0".to_string());
    }

    let entity = world
        .spawn((
            Transform::new(
                Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                map_id,
                0,
            ),
            Mobile {
                name_mod: Some(name.to_string()),
                ..Mobile::default()
            },
            CombatStats::default(),
            CombatState::default(),
            Combatant,
            UoAppearance {
                body_type: body_id,
                hue,
                notoriety: 1,
                ..UoAppearance::default()
            },
            NetworkSync::default(),
            Tag::new(name),
        ))
        .id();

    let Some(serial) = world
        .get_resource_mut::<EntityMappingManager>()
        .map(|mut mapping| mapping.register_entity(entity))
    else {
        world.despawn(entity);
        return Err("缺少 EntityMappingManager，無法配發生物 Serial".to_string());
    };
    world.entity_mut(entity).insert(NetworkSerial::new(serial));

    sync_unseen_mobile_to_aoi(world, entity, "GM [add 生物");
    persist_entity_async(world, entity);
    Ok(SpawnResult { entity, serial })
}

/// 刪除單一物品／NPC：廣播 `0x1D`、清除橋接快取、解除 Serial 並移除持久化紀錄。
///
/// 玩家實體一律拒絕（避免誤刪在線角色）。
pub fn delete_world_entity(world: &mut World, entity: Entity) -> Result<u32, String> {
    trace!(?entity, "delete_world_entity entry");
    if world.get::<Player>(entity).is_some() {
        return Err("不可刪除玩家角色".to_string());
    }
    if world.get_entity(entity).is_err() {
        return Err("目標實體已不存在".to_string());
    }

    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
        .unwrap_or(0);
    let location = world.get::<Transform>(entity).map(|transform| {
        (
            transform.map_id,
            transform.position.x.round() as i32,
            transform.position.y.round() as i32,
        )
    });

    if let (Some((map_id, x, y)), true) = (location, serial != 0) {
        let recipients: Vec<SessionId> = {
            let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
            query
                .iter(world)
                .filter(|(transform, _)| {
                    transform.map_id == map_id
                        && is_within_aoi(
                            x,
                            y,
                            transform.position.x.round() as i32,
                            transform.position.y.round() as i32,
                            DEFAULT_AOI_VIEW_RADIUS,
                        )
                })
                .map(|(_, link)| link.session_id)
                .collect()
        };
        if !recipients.is_empty()
            && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        {
            for session_id in recipients {
                let _ = bridge.send_event(
                    session_id,
                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                );
            }
        }
    }

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.forget_entity_visibility(entity, serial);
    }
    // `GM-17`：同步清除靜態建築表紀錄，避免重啟後復活
    crate::core::gm_build::notify_locked_building_removed(world, entity);
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.unregister_entity(entity);
    }

    let persistent_id = entity.to_bits();
    world.despawn(entity);
    trace!(?entity, serial, persistent_id, "delete_world_entity despawned");
    delete_persisted_entity_async(world, persistent_id);
    Ok(serial)
}

/// `[wipe`：清理指定半徑內「可移動地面物品」，回傳移除數量。
pub fn wipe_dynamic_ground_items(
    world: &mut World,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    radius: i32,
) -> usize {
    let targets: Vec<Entity> = {
        let mut query = world.query_filtered::<(Entity, &Transform, &Item, &ItemLocation), ()>();
        query
            .iter(world)
            .filter(|(_, transform, item, location)| {
                **location == ItemLocation::Ground
                    && item.movable
                    && !item.quest_item
                    && transform.map_id == map_id
                    && is_within_aoi(
                        center_x,
                        center_y,
                        transform.position.x.round() as i32,
                        transform.position.y.round() as i32,
                        radius,
                    )
            })
            .map(|(entity, _, _, _)| entity)
            .collect()
    };

    let mut removed = 0usize;
    for entity in targets {
        if delete_world_entity(world, entity).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// `[inc`：調整目標的 X／Y／Z（X/Y 鉗制 0..=65535、Z 鉗制 i8），並即時同步周邊客戶端。
pub fn adjust_entity_coordinate(
    world: &mut World,
    entity: Entity,
    axis: CoordinateAxis,
    delta: i32,
) -> Result<String, String> {
    let (x, y, z) = {
        let Some(mut transform) = world.get_mut::<Transform>(entity) else {
            return Err("目標缺少座標資料".to_string());
        };
        match axis {
            CoordinateAxis::X => {
                transform.position.x = (transform.position.x.round() as i32 + delta)
                    .clamp(0, i32::from(u16::MAX)) as f32;
            }
            CoordinateAxis::Y => {
                transform.position.y = (transform.position.y.round() as i32 + delta)
                    .clamp(0, i32::from(u16::MAX)) as f32;
            }
            CoordinateAxis::Z => {
                transform.position.z = (transform.position.z.round() as i32 + delta)
                    .clamp(i32::from(i8::MIN), i32::from(i8::MAX))
                    as f32;
            }
        }
        (
            transform.position.x.round() as i32,
            transform.position.y.round() as i32,
            transform.position.z.round() as i32,
        )
    };

    sync_entity_visual_state(world, entity);
    persist_entity_async(world, entity);
    Ok(format!(
        "{axis} → x={x} y={y} z={z}",
        axis = axis.label_zh()
    ))
}

/// `[hue`：修改物品色碼或生物外觀染色。
pub fn apply_entity_hue(world: &mut World, entity: Entity, hue: u16) -> Result<String, String> {
    if let Some(mut appearance) = world.get_mut::<UoAppearance>(entity) {
        appearance.hue = hue;
        broadcast_body_mod(world, entity);
        persist_entity_async(world, entity);
        return Ok(format!("生物染色設為 0x{hue:04X}"));
    }
    if let Some(mut item) = world.get_mut::<Item>(entity) {
        item.color = hue;
        refresh_ground_item_in_aoi(world, entity);
        persist_entity_async(world, entity);
        return Ok(format!("物品染色設為 0x{hue:04X}"));
    }
    Err("目標不支援染色（缺少外觀或物品組件）".to_string())
}

/// 家具／牆體常見的偶奇對稱翻面（`[待確認規格]`：UO 家具多以相鄰 ItemID 表示左右朝向）。
const FLIP_ITEM_RANGES: &[(u16, u16)] = &[
    (0x0A2A, 0x0AFF), // 桌椅、小型家具
    (0x0B00, 0x0BFF), // 家具
    (0x0C0B, 0x0C5F), // 大型家具
    (0x0D00, 0x0D8F), // 裝飾與壁飾
    (0x0E3F, 0x0E42), // 小型擺飾
];

/// 計算非門扇物品的翻面 ItemID（無對應規則時回傳 `None`）。
pub fn flip_furniture_item_id(item_id: u16) -> Option<u16> {
    if !FLIP_ITEM_RANGES
        .iter()
        .any(|(start, end)| (*start..=*end).contains(&item_id))
    {
        return None;
    }
    Some(if item_id & 1 == 0 {
        item_id.saturating_add(1)
    } else {
        item_id.saturating_sub(1)
    })
}

/// `[flip`：門扇依標準門組旋轉至下一朝向，家具則切換對稱 ItemID。
pub fn flip_entity_facing(world: &mut World, entity: Entity) -> Result<String, String> {
    let Some(current_id) = world.get::<Item>(entity).map(|item| item.item_id) else {
        return Err("目標不是可翻面的物品".to_string());
    };

    let door_update = {
        let Some(mut door) = world.get_mut::<DoorComponent>(entity) else {
            return flip_furniture_item(world, entity, current_id);
        };
        let current_closed = door.closed_id;
        let (next_closed, next_open, dx, dy) = flip_door_spec(current_closed)
            .ok_or_else(|| format!("ItemID 0x{current_id:04X} 不屬於標準門組，無法翻轉"))?;
        let was_open = door.is_open;
        door.closed_id = next_closed;
        door.open_id = next_open;
        door.open_offset_dx = dx;
        door.open_offset_dy = dy;
        (next_closed, if was_open { next_open } else { next_closed })
    };
    let (next_closed, next_display) = door_update;
    if let Some(mut item) = world.get_mut::<Item>(entity) {
        item.item_id = next_display;
    }
    refresh_ground_item_in_aoi(world, entity);
    persist_entity_async(world, entity);
    Ok(format!(
        "門扇翻面：0x{current_id:04X} → 0x{next_display:04X}（closed=0x{next_closed:04X}）"
    ))
}

/// 非門扇物品的對稱 ItemID 翻面（獨立函式以維持門扇分支的借用範圍清晰）。
fn flip_furniture_item(
    world: &mut World,
    entity: Entity,
    current_id: u16,
) -> Result<String, String> {
    let Some(next_id) = flip_furniture_item_id(current_id) else {
        return Err(format!("ItemID 0x{current_id:04X} 未支援翻面"));
    };
    if let Some(mut item) = world.get_mut::<Item>(entity) {
        item.item_id = next_id;
    }
    refresh_ground_item_in_aoi(world, entity);
    persist_entity_async(world, entity);
    Ok(format!("物品翻面：0x{current_id:04X} → 0x{next_id:04X}"))
}

/// 依實體類型選擇視覺同步方式（生物 `0x77`／`0x78`、地面物品 `0x1A`）。
fn sync_entity_visual_state(world: &mut World, entity: Entity) {
    if world.get::<Mobile>(entity).is_some() {
        broadcast_body_mod(world, entity);
    } else if world.get::<Item>(entity).is_some()
        && world.get::<ItemLocation>(entity) == Some(&ItemLocation::Ground)
    {
        refresh_ground_item_in_aoi(world, entity);
    }
}

/// 擷取快照並以非阻塞背景管線持久化單一實體（無持久化資源時靜默略過）。
pub(crate) fn persist_entity_async(world: &mut World, entity: Entity) {
    let Some((repository, worker)) = world.get_resource::<PersistenceSystem>().and_then(|ps| {
        ps.entity_repository
            .clone()
            .map(|repository| (repository, ps.snapshot_worker.clone()))
    }) else {
        return;
    };

    let Some(snapshot) = repository.snapshot_entity(entity, world) else {
        debug!("GM 世界操作略過持久化：實體 {entity:?} 無可序列化組件");
        return;
    };
    let Some(worker) = worker else {
        debug!("GM 世界操作略過持久化：背景快照管線未啟動");
        return;
    };
    if let Err(error) = worker.try_send_entity(snapshot) {
        debug!("GM 世界操作派發持久化失敗（{entity:?}）：{error}");
    }
}

/// 非阻塞移除持久化紀錄。
fn delete_persisted_entity_async(world: &mut World, persistent_id: u64) {
    trace!(entity_id = persistent_id, "delete_persisted_entity_async entry");
    let Some(worker) = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.snapshot_worker.clone())
    else {
        return;
    };
    if let Err(error) = worker.try_send_delete(persistent_id) {
        debug!("GM 世界操作派發持久化刪除失敗（{persistent_id}）：{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world_with_mapping() -> World {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::default());
        world
    }

    #[test]
    fn parse_numeric_spawn_spec_uses_mobile_and_item_ranges() {
        let mut world = world_with_mapping();
        assert!(matches!(
            resolve_spawn_spec(&mut world, "0x0190", None),
            Ok(SpawnSpec::Mobile {
                body_id: 0x0190,
                ..
            })
        ));
        assert!(matches!(
            resolve_spawn_spec(&mut world, "0x0EED", Some(50)),
            Ok(SpawnSpec::Item {
                item_id: 0x0EED,
                amount: 50,
                ..
            })
        ));
        assert!(matches!(
            resolve_spawn_spec(&mut world, "npc:0x000C", None),
            Ok(SpawnSpec::Mobile {
                body_id: 0x000C,
                ..
            })
        ));
        assert!(resolve_spawn_spec(&mut world, "0", None).is_err());
        assert!(resolve_spawn_spec(&mut world, "not-a-template", None).is_err());
    }

    #[test]
    fn spawn_item_registers_unique_item_serial() {
        let mut world = world_with_mapping();
        let first =
            spawn_item_at(&mut world, 0x0EED, 25, 0, "金幣", 100, 100, 0, 0).expect("生成物品");
        let second =
            spawn_item_at(&mut world, 0x0EED, 25, 0, "金幣", 101, 100, 0, 0).expect("生成物品");
        assert_ne!(first.serial, second.serial);
        assert!((0x4000_0000..0x8000_0000).contains(&first.serial));
    }

    #[test]
    fn adjust_hue_and_flip_apply_to_item() {
        let mut world = world_with_mapping();
        let created =
            spawn_item_at(&mut world, 0x0A2A, 1, 0, "木椅", 50, 50, 0, 0).expect("生成物品");

        adjust_entity_coordinate(&mut world, created.entity, CoordinateAxis::X, 5).expect("位移");
        let transform = world.get::<Transform>(created.entity).expect("transform");
        assert_eq!(transform.position.x, 55.0);

        apply_entity_hue(&mut world, created.entity, 0x0481).expect("染色");
        let item = world.get::<Item>(created.entity).expect("item");
        assert_eq!(item.color, 0x0481);

        flip_entity_facing(&mut world, created.entity).expect("翻面");
        let flipped = world.get::<Item>(created.entity).expect("item");
        assert_eq!(flipped.item_id, 0x0A2B);
    }

    #[test]
    fn add_probe_0x457e_resolves_item_spec_like_controls() {
        let mut world = world_with_mapping();

        let spec = resolve_spawn_spec(&mut world, "0x457E", None).expect("解析 0x457E");
        match spec {
            SpawnSpec::Item {
                item_id,
                amount,
                hue,
                name,
            } => {
                assert_eq!(item_id, 0x457E);
                assert_eq!(amount, 1);
                assert_eq!(hue, 0);
                assert_eq!(name, default_item_name(0x457E));
            }
            other => panic!("預期 0x457E 解析為 SpawnSpec::Item，實際: {other:?}"),
        }

        assert!(matches!(
            resolve_spawn_spec(&mut world, "0x1F03", None),
            Ok(SpawnSpec::Item {
                item_id: 0x1F03,
                ..
            })
        ));
        assert!(matches!(
            resolve_spawn_spec(&mut world, "0x1515", None),
            Ok(SpawnSpec::Item {
                item_id: 0x1515,
                ..
            })
        ));
    }

    #[test]
    fn add_probe_0x457e_spawn_and_world_item_packet_symmetric() {
        let mut world = world_with_mapping();

        let cases: [(u16, &str, u16, u16, i8); 3] = [
            (0x457E, "SA 翼甲", 1483, 1629, 20),
            (0x1F03, "長袍", 1497, 1630, 10),
            (0x1515, "披風", 1496, 1630, 10),
        ];

        for (expected_id, label, x, y, z) in cases {
            let result = spawn_item_at(&mut world, expected_id, 1, 0, label, x, y, z, 0)
                .expect("生成物品");
            assert!((0x4000_0000..0x8000_0000).contains(&result.serial));

            let item = world.get::<Item>(result.entity).expect("item");
            assert_eq!(item.item_id, expected_id);
            assert_eq!(item.amount, 1);
            assert_eq!(item.color, 0);

            let pkt = crate::core::item_network::world_item_packet(
                result.serial,
                item,
                i32::from(x),
                i32::from(y),
                z,
            );
            assert!(matches!(
                pkt,
                UoPacket::WorldItem {
                    serial,
                    item_id,
                    amount: 1,
                    x: pkt_x,
                    y: pkt_y,
                    z: pkt_z,
                    hue: 0,
                    ..
                } if serial == result.serial
                    && item_id == expected_id
                    && pkt_x == x
                    && pkt_y == y
                    && pkt_z == z
            ));
        }
    }
}
