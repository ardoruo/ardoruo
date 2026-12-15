//! 實體持久化與組件序列化
//!
//! 定義 `EntityData`、`ComponentSerializer` 與 11 個內置 ECS 組件序列化器，
//! 並將 `EntityRepository` 別名指向 SQLite WAL 版 `SqliteEntityStore`。

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::persistence::PersistenceResult;

use crate::core::ecs::components::{
    ABSOLUTE_STAT_MAX, AccessControl, AccessLevel, CharacterAppearance, DEFAULT_STAT_CAP,
    DEFAULT_STAT_MAX, Item, Mobile, NetworkSync, PersistedPlayerItems, Player, StatLockState, Tag,
    Transform, VendorBuyItem, VendorShopContainer, VendorShopContainers, VendorShopSyncState,
    decode_persisted_player_items,
};
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::vendor::vendor_shop_item_coords;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{ContainerPosition, ItemLocation};
use crate::core::ecs::systems::combat::{CombatState, CombatStats};
use crate::core::ecs::systems::inventory::{EquipSlot, Equipment, Inventory};
use crate::core::ecs::systems::resurrection_fee::ResurrectionQuota;
use crate::core::ecs::systems::return_to_town::ReturnToTownQuota;
use crate::core::ecs::systems::skill::{Skill, SkillId, SkillLockState, SkillSet};
use crate::core::ecs::systems::virtues::{PlayerVirtues, VIRTUE_COUNT, VirtueConfig};
use crate::core::network_bridge::PlayerProfile;

pub use crate::persistence::sqlite_entity_store::SqliteEntityStore as EntityRepository;

/// 實體序列化數據結構
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityData {
    pub entity_id: u64,
    pub components: HashMap<String, Vec<u8>>,
    pub last_modified: u64,
    pub version: u32,
}

/// 組件序列化器特徵
pub trait ComponentSerializer: Send + Sync {
    fn component_name(&self) -> &'static str;
    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>>;
    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()>;
}

/// 建立預設的 11 個內置組件序列化器對映表
pub(crate) fn default_component_serializers() -> HashMap<&'static str, Arc<dyn ComponentSerializer>>
{
    let mut serializers: HashMap<&'static str, Arc<dyn ComponentSerializer>> = HashMap::new();
    serializers.insert("Transform", Arc::new(TransformSerializer));
    serializers.insert("Mobile", Arc::new(MobileSerializer));
    serializers.insert("Item", Arc::new(ItemSerializer));
    serializers.insert("Player", Arc::new(PlayerSerializer));
    serializers.insert("AccessControl", Arc::new(AccessControlSerializer));
    serializers.insert("NetworkSync", Arc::new(NetworkSyncSerializer));
    serializers.insert("Tag", Arc::new(TagSerializer));
    serializers.insert("CombatStats", Arc::new(CombatStatsSerializer));
    serializers.insert("CombatState", Arc::new(CombatStateSerializer));
    serializers.insert("Inventory", Arc::new(InventorySerializer));
    serializers.insert("Equipment", Arc::new(EquipmentSerializer));
    serializers.insert("SkillSet", Arc::new(SkillSetSerializer));
    serializers.insert(
        "CharacterAppearance",
        Arc::new(CharacterAppearanceSerializer),
    );
    serializers.insert(
        "PersistedPlayerItems",
        Arc::new(PersistedPlayerItemsSerializer),
    );
    serializers.insert("PlayerProfile", Arc::new(PlayerProfileSerializer));
    serializers.insert("PlayerVirtues", Arc::new(PlayerVirtuesSerializer));
    serializers.insert("ResurrectionQuota", Arc::new(ResurrectionQuotaSerializer));
    serializers.insert("ReturnToTownQuota", Arc::new(ReturnToTownQuotaSerializer));
    serializers.insert(
        "VendorShopContainers",
        Arc::new(VendorShopContainersSerializer),
    );
    serializers.insert(
        "VendorShopContainer",
        Arc::new(VendorShopContainerSerializer),
    );
    serializers.insert("VendorBuyItem", Arc::new(VendorBuyItemSerializer));
    serializers.insert("VendorShopSyncState", Arc::new(VendorShopSyncStateSerializer));
    serializers
}

/// 僅以記憶體預設組件序列化器擷取實體快照並指定持久化 `entity_id`（無任何磁碟 I/O）
pub fn snapshot_entity_with_defaults(
    entity: Entity,
    persistent_entity_id: u64,
    world: &World,
) -> Option<EntityData> {
    static SERIALIZERS: OnceLock<HashMap<&'static str, Arc<dyn ComponentSerializer>>> =
        OnceLock::new();
    let serializers = SERIALIZERS.get_or_init(default_component_serializers);
    let mut components = HashMap::new();

    for (name, serializer) in serializers.iter() {
        if let Some(data) = serializer.serialize(entity, world) {
            components.insert((*name).to_string(), data);
        }
    }

    if components.is_empty() {
        return None;
    }

    Some(EntityData {
        entity_id: persistent_entity_id,
        components,
        last_modified: chrono::Utc::now().timestamp() as u64,
        version: 1,
    })
}

// ========== 內置組件序列化器實現 ==========

struct TransformSerializer;

impl ComponentSerializer for TransformSerializer {
    fn component_name(&self) -> &'static str {
        "Transform"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Transform>(entity).map(|transform| {
            let data = (
                transform.position.x,
                transform.position.y,
                transform.position.z,
                transform.rotation.x,
                transform.rotation.y,
                transform.rotation.z,
                transform.rotation.w,
                transform.scale,
                transform.map_id,
                transform.facing,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (x, y, z, rx, ry, rz, rw, scale, map_id, facing): (
            f32,
            f32,
            f32,
            f32,
            f32,
            f32,
            f32,
            f32,
            u8,
            u8,
        ) = bincode::deserialize(data)?;

        world.entity_mut(entity).insert(Transform {
            position: glam::Vec3::new(x, y, z),
            rotation: glam::Quat::from_xyzw(rx, ry, rz, rw),
            scale,
            map_id,
            facing,
        });

        Ok(())
    }
}

struct MobileSerializer;

impl ComponentSerializer for MobileSerializer {
    fn component_name(&self) -> &'static str {
        "Mobile"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Mobile>(entity).map(|mobile| {
            let data = (
                mobile.max_speed,
                mobile.velocity.x,
                mobile.velocity.y,
                mobile.velocity.z,
                mobile.is_moving,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (max_speed, vx, vy, vz, is_moving): (f32, f32, f32, f32, bool) =
            bincode::deserialize(data)?;

        world.entity_mut(entity).insert(Mobile {
            max_speed,
            velocity: glam::Vec3::new(vx, vy, vz),
            is_moving,
            ..Default::default()
        });

        Ok(())
    }
}

struct ItemSerializer;

impl ComponentSerializer for ItemSerializer {
    fn component_name(&self) -> &'static str {
        "Item"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Item>(entity).map(|item| {
            let data = (
                item.item_id,
                item.amount,
                item.weight,
                item.durability,
                item.max_durability,
                item.value,
                item.quality,
                item.color,
                item.movable,
                item.stackable,
                item.breakable,
                item.name.clone(),
                item.worth,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        type ItemTuple = (
            u16,
            u16,
            u16,
            u16,
            u16,
            u32,
            u8,
            u16,
            bool,
            bool,
            bool,
            String,
            u64,
        );
        type LegacyItemTuple = (
            u16,
            u16,
            u16,
            u16,
            u16,
            u32,
            u8,
            u16,
            bool,
            bool,
            bool,
            String,
        );

        let (
            item_id,
            amount,
            weight,
            durability,
            max_durability,
            value,
            quality,
            color,
            movable,
            stackable,
            breakable,
            name,
            worth,
        ) = match bincode::deserialize::<ItemTuple>(data) {
            Ok(values) => values,
            Err(_) => {
                let (
                    item_id,
                    amount,
                    weight,
                    durability,
                    max_durability,
                    value,
                    quality,
                    color,
                    movable,
                    stackable,
                    breakable,
                    name,
                ): LegacyItemTuple = bincode::deserialize(data)?;
                (
                    item_id,
                    amount,
                    weight,
                    durability,
                    max_durability,
                    value,
                    quality,
                    color,
                    movable,
                    stackable,
                    breakable,
                    name,
                    0,
                )
            }
        };

        world.entity_mut(entity).insert(Item {
            item_id,
            amount,
            weight,
            durability,
            max_durability,
            value,
            quality,
            color,
            movable,
            stackable,
            breakable,
            name,
            worth,
            ..Default::default()
        });

        Ok(())
    }
}

struct PlayerSerializer;

/// Player 組件在 Sled/SQLite 中的舊版可序列化快照欄位（向後相容）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayerPersistDataV1 {
    account_name: String,
    character_name: String,
    player_id: u32,
    hit_points: u16,
    max_hit_points: u16,
    mana: u16,
    max_mana: u16,
    stamina: u16,
    max_stamina: u16,
    strength: u16,
    dexterity: u16,
    intelligence: u16,
    skills: Vec<(u16, u16)>,
    backpack_capacity: u16,
    current_weight: u16,
    in_combat: bool,
    tithing_points: u32,
    karma: i32,
    fame: i32,
}

/// Player 組件在 Sled/SQLite 中的可序列化快照欄位。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayerPersistData {
    account_name: String,
    character_name: String,
    player_id: u32,
    hit_points: u16,
    max_hit_points: u16,
    mana: u16,
    max_mana: u16,
    stamina: u16,
    max_stamina: u16,
    strength: u16,
    dexterity: u16,
    intelligence: u16,
    skills: Vec<(u16, u16)>,
    backpack_capacity: u16,
    current_weight: u16,
    in_combat: bool,
    tithing_points: u32,
    karma: i32,
    fame: i32,
    followers: u8,
    followers_max: u8,
    murder_counts: u32,
    criminal: bool,
}

/// Player 組件最新快照（V3）：新增三圍上限與鎖定狀態。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayerPersistDataV3 {
    account_name: String,
    character_name: String,
    player_id: u32,
    hit_points: u16,
    max_hit_points: u16,
    mana: u16,
    max_mana: u16,
    stamina: u16,
    max_stamina: u16,
    strength: u16,
    dexterity: u16,
    intelligence: u16,
    stat_cap: u16,
    stat_max: u16,
    strength_lock: u8,
    dexterity_lock: u8,
    intelligence_lock: u8,
    skills: Vec<(u16, u16)>,
    backpack_capacity: u16,
    current_weight: u16,
    in_combat: bool,
    tithing_points: u32,
    karma: i32,
    fame: i32,
    followers: u8,
    followers_max: u8,
    murder_counts: u32,
    criminal: bool,
}

fn decode_stat_lock(value: u8) -> StatLockState {
    match value {
        1 => StatLockState::Down,
        2 => StatLockState::Locked,
        _ => StatLockState::Up,
    }
}

fn encode_stat_lock(lock: StatLockState) -> u8 {
    match lock {
        StatLockState::Up => 0,
        StatLockState::Down => 1,
        StatLockState::Locked => 2,
    }
}

impl ComponentSerializer for PlayerSerializer {
    fn component_name(&self) -> &'static str {
        "Player"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Player>(entity).map(|player| {
            let data = PlayerPersistDataV3 {
                account_name: player.account_name.clone(),
                character_name: player.character_name.clone(),
                player_id: player.player_id,
                hit_points: player.hit_points,
                max_hit_points: player.max_hit_points,
                mana: player.mana,
                max_mana: player.max_mana,
                stamina: player.stamina,
                max_stamina: player.max_stamina,
                strength: player.strength,
                dexterity: player.dexterity,
                intelligence: player.intelligence,
                stat_cap: player.stat_cap,
                stat_max: player.stat_max,
                strength_lock: encode_stat_lock(player.strength_lock),
                dexterity_lock: encode_stat_lock(player.dexterity_lock),
                intelligence_lock: encode_stat_lock(player.intelligence_lock),
                skills: player.skills.clone(),
                backpack_capacity: player.backpack_capacity,
                current_weight: player.current_weight,
                in_combat: player.in_combat,
                tithing_points: player.tithing_points,
                karma: player.karma(),
                fame: player.fame(),
                followers: player.followers(),
                followers_max: player.followers_max(),
                murder_counts: player.murder_counts(),
                criminal: player.is_criminal(),
            };
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        use crate::core::ecs::components::{
            DEFAULT_FOLLOWERS_MAX, FAME_MAX, FAME_MIN, KARMA_MAX, KARMA_MIN, MURDER_COUNTS_MAX,
            MURDER_COUNTS_MIN,
        };

        let player = if let Ok(v3) = bincode::deserialize::<PlayerPersistDataV3>(data) {
            Player {
                account_name: v3.account_name,
                character_name: v3.character_name,
                player_id: v3.player_id,
                hit_points: v3.hit_points,
                max_hit_points: v3.max_hit_points,
                mana: v3.mana,
                max_mana: v3.max_mana,
                stamina: v3.stamina,
                max_stamina: v3.max_stamina,
                strength: v3.strength,
                dexterity: v3.dexterity,
                intelligence: v3.intelligence,
                stat_cap: v3.stat_cap.max(1),
                stat_max: v3.stat_max.clamp(1, ABSOLUTE_STAT_MAX),
                strength_lock: decode_stat_lock(v3.strength_lock),
                dexterity_lock: decode_stat_lock(v3.dexterity_lock),
                intelligence_lock: decode_stat_lock(v3.intelligence_lock),
                last_stat_gain: None,
                skills: v3.skills,
                backpack_capacity: v3.backpack_capacity,
                current_weight: v3.current_weight,
                in_combat: v3.in_combat,
                tithing_points: v3.tithing_points,
                karma: v3.karma.clamp(KARMA_MIN, KARMA_MAX),
                fame: v3.fame.clamp(FAME_MIN, FAME_MAX),
                murder_counts: v3.murder_counts.clamp(MURDER_COUNTS_MIN, MURDER_COUNTS_MAX),
                criminal: v3.criminal,
                followers: v3.followers.min(v3.followers_max),
                followers_max: v3.followers_max,
            }
        } else if let Ok(v2) = bincode::deserialize::<PlayerPersistData>(data) {
            Player {
                account_name: v2.account_name,
                character_name: v2.character_name,
                player_id: v2.player_id,
                hit_points: v2.hit_points,
                max_hit_points: v2.max_hit_points,
                mana: v2.mana,
                max_mana: v2.max_mana,
                stamina: v2.stamina,
                max_stamina: v2.max_stamina,
                strength: v2.strength,
                dexterity: v2.dexterity,
                intelligence: v2.intelligence,
                stat_cap: DEFAULT_STAT_CAP,
                stat_max: DEFAULT_STAT_MAX,
                strength_lock: StatLockState::Up,
                dexterity_lock: StatLockState::Up,
                intelligence_lock: StatLockState::Up,
                last_stat_gain: None,
                skills: v2.skills,
                backpack_capacity: v2.backpack_capacity,
                current_weight: v2.current_weight,
                in_combat: v2.in_combat,
                tithing_points: v2.tithing_points,
                karma: v2.karma.clamp(KARMA_MIN, KARMA_MAX),
                fame: v2.fame.clamp(FAME_MIN, FAME_MAX),
                murder_counts: v2.murder_counts.clamp(MURDER_COUNTS_MIN, MURDER_COUNTS_MAX),
                criminal: v2.criminal,
                followers: v2.followers.min(v2.followers_max),
                followers_max: v2.followers_max,
            }
        } else {
            let v1: PlayerPersistDataV1 = bincode::deserialize(data)?;
            Player {
                account_name: v1.account_name,
                character_name: v1.character_name,
                player_id: v1.player_id,
                hit_points: v1.hit_points,
                max_hit_points: v1.max_hit_points,
                mana: v1.mana,
                max_mana: v1.max_mana,
                stamina: v1.stamina,
                max_stamina: v1.max_stamina,
                strength: v1.strength,
                dexterity: v1.dexterity,
                intelligence: v1.intelligence,
                stat_cap: DEFAULT_STAT_CAP,
                stat_max: DEFAULT_STAT_MAX,
                strength_lock: StatLockState::Up,
                dexterity_lock: StatLockState::Up,
                intelligence_lock: StatLockState::Up,
                last_stat_gain: None,
                skills: v1.skills,
                backpack_capacity: v1.backpack_capacity,
                current_weight: v1.current_weight,
                in_combat: v1.in_combat,
                tithing_points: v1.tithing_points,
                karma: v1.karma.clamp(KARMA_MIN, KARMA_MAX),
                fame: v1.fame.clamp(FAME_MIN, FAME_MAX),
                murder_counts: 0,
                criminal: false,
                followers: 0,
                followers_max: DEFAULT_FOLLOWERS_MAX,
            }
        };

        world.entity_mut(entity).insert(player);

        Ok(())
    }
}

struct NetworkSyncSerializer;

impl ComponentSerializer for NetworkSyncSerializer {
    fn component_name(&self) -> &'static str {
        "NetworkSync"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<NetworkSync>(entity).map(|sync| {
            let data = (
                sync.sync_interval.as_millis() as u64,
                sync.dirty_flags,
                sync.needs_sync,
                sync.current_sequence,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (interval_ms, dirty_flags, needs_sync, current_sequence): (u64, u32, bool, u32) =
            bincode::deserialize(data)?;

        world.entity_mut(entity).insert(NetworkSync {
            sync_interval: std::time::Duration::from_millis(interval_ms),
            dirty_flags,
            needs_sync,
            current_sequence,
            ..Default::default()
        });

        Ok(())
    }
}

struct AccessControlSerializer;

impl ComponentSerializer for AccessControlSerializer {
    fn component_name(&self) -> &'static str {
        "AccessControl"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<AccessControl>(entity).map(|access| {
            let data = (
                access.access_level as u8,
                access.is_invulnerable,
                access.is_hidden,
                access.is_noclip,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        // 相容舊版 3 欄位（u8, bool, bool）紀錄：缺少 `is_noclip` 時安全回退為 false。
        let (level, is_invulnerable, is_hidden, is_noclip) =
            match bincode::deserialize::<(u8, bool, bool, bool)>(data) {
                Ok(values) => values,
                Err(_) => {
                    let (level, is_invulnerable, is_hidden): (u8, bool, bool) =
                        bincode::deserialize(data)?;
                    (level, is_invulnerable, is_hidden, false)
                }
            };
        world.entity_mut(entity).insert(AccessControl {
            access_level: AccessLevel::from_u8(level),
            is_invulnerable,
            is_hidden,
            is_noclip,
        });

        Ok(())
    }
}

struct TagSerializer;

impl ComponentSerializer for TagSerializer {
    fn component_name(&self) -> &'static str {
        "Tag"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<Tag>(entity)
            .map(|tag| bincode::serialize(&tag.0).unwrap_or_default())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let name: String = bincode::deserialize(data)?;

        world.entity_mut(entity).insert(Tag(name));
        Ok(())
    }
}

// ========== 新增組件序列化器實現 ==========

struct CombatStatsSerializer;

impl ComponentSerializer for CombatStatsSerializer {
    fn component_name(&self) -> &'static str {
        "CombatStats"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<CombatStats>(entity).map(|stats| {
            let data = (
                stats.strength,
                stats.dexterity,
                stats.intelligence,
                stats.hit_points,
                stats.max_hit_points,
                stats.mana,
                stats.max_mana,
                stats.stamina,
                stats.max_stamina,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (
            strength,
            dexterity,
            intelligence,
            hit_points,
            max_hit_points,
            mana,
            max_mana,
            stamina,
            max_stamina,
        ): (u16, u16, u16, u16, u16, u16, u16, u16, u16) = bincode::deserialize(data)?;

        world.entity_mut(entity).insert(CombatStats {
            strength,
            dexterity,
            intelligence,
            hit_points,
            max_hit_points,
            mana,
            max_mana,
            stamina,
            max_stamina,
            ..Default::default()
        });

        Ok(())
    }
}

struct CombatStateSerializer;

impl ComponentSerializer for CombatStateSerializer {
    fn component_name(&self) -> &'static str {
        "CombatState"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<CombatState>(entity).map(|state| {
            // 注意：Instant 和 Duration 需要特殊處理
            // 我們序列化為時間戳和毫秒數
            let in_combat = state.in_combat;
            let combat_target = state.combat_target.map(|e| e.to_bits());
            let last_attack_time = state.last_attack_time.elapsed().as_millis() as u64;
            let attack_cooldown = state.attack_cooldown.as_millis() as u64;
            let combat_start_time = state
                .combat_start_time
                .map(|t| t.elapsed().as_millis() as u64);

            let data = (
                in_combat,
                combat_target,
                last_attack_time,
                attack_cooldown,
                combat_start_time,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (
            in_combat,
            combat_target,
            last_attack_time_ms,
            attack_cooldown_ms,
            combat_start_time_ms,
        ): (bool, Option<u64>, u64, u64, Option<u64>) = bincode::deserialize(data)?;

        let now = std::time::Instant::now();
        let last_attack_time = now
            .checked_sub(std::time::Duration::from_millis(last_attack_time_ms))
            .unwrap_or(now);
        let attack_cooldown = std::time::Duration::from_millis(attack_cooldown_ms);
        let combat_start_time = combat_start_time_ms.map(|ms| {
            now.checked_sub(std::time::Duration::from_millis(ms))
                .unwrap_or(now)
        });

        world.entity_mut(entity).insert(CombatState {
            in_combat,
            combat_target: combat_target.map(Entity::from_bits),
            last_attack_time,
            attack_cooldown,
            combat_start_time,
        });

        Ok(())
    }
}

struct InventorySerializer;

impl ComponentSerializer for InventorySerializer {
    fn component_name(&self) -> &'static str {
        "Inventory"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Inventory>(entity).map(|inventory| {
            let item_ids: Vec<u64> = inventory.items.iter().map(|e| e.to_bits()).collect();
            let data = (
                item_ids,
                inventory.max_slots,
                inventory.max_weight,
                inventory.current_weight,
                inventory.gold,
            );
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (item_ids, max_slots, max_weight, current_weight, gold): (
            Vec<u64>,
            u16,
            u16,
            u16,
            u32,
        ) = bincode::deserialize(data)?;

        let items: Vec<Entity> = item_ids.into_iter().map(Entity::from_bits).collect();

        world.entity_mut(entity).insert(Inventory {
            items,
            max_slots,
            max_weight,
            current_weight,
            gold,
        });

        Ok(())
    }
}

struct EquipmentSerializer;

impl ComponentSerializer for EquipmentSerializer {
    fn component_name(&self) -> &'static str {
        "Equipment"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<Equipment>(entity).map(|equipment| {
            // 序列化裝備槽位和對應的實體 ID
            let slots: Vec<(u8, u64)> = equipment
                .slots
                .iter()
                .map(|(slot, entity)| {
                    let slot_id = match slot {
                        EquipSlot::Head => 0,
                        EquipSlot::Neck => 1,
                        EquipSlot::Chest => 2,
                        EquipSlot::Arms => 3,
                        EquipSlot::Hands => 4,
                        EquipSlot::Legs => 5,
                        EquipSlot::Feet => 6,
                        EquipSlot::MainHand => 7,
                        EquipSlot::OffHand => 8,
                        EquipSlot::Ring1 => 9,
                        EquipSlot::Ring2 => 10,
                        EquipSlot::Talisman => 11,
                    };
                    (slot_id, entity.to_bits())
                })
                .collect();

            bincode::serialize(&slots).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let slots_data: Vec<(u8, u64)> = bincode::deserialize(data)?;

        use std::collections::HashMap;
        let mut slots = HashMap::new();

        for (slot_id, entity_bits) in slots_data {
            let slot = match slot_id {
                0 => EquipSlot::Head,
                1 => EquipSlot::Neck,
                2 => EquipSlot::Chest,
                3 => EquipSlot::Arms,
                4 => EquipSlot::Hands,
                5 => EquipSlot::Legs,
                6 => EquipSlot::Feet,
                7 => EquipSlot::MainHand,
                8 => EquipSlot::OffHand,
                9 => EquipSlot::Ring1,
                10 => EquipSlot::Ring2,
                11 => EquipSlot::Talisman,
                _ => continue, // 忽略無效的槽位 ID
            };

            slots.insert(slot, Entity::from_bits(entity_bits));
        }

        world.entity_mut(entity).insert(Equipment { slots });
        Ok(())
    }
}

struct SkillSetSerializer;

impl ComponentSerializer for SkillSetSerializer {
    fn component_name(&self) -> &'static str {
        "SkillSet"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<SkillSet>(entity).map(|skill_set| {
            // 序列化技能數據
            let skills_data: Vec<(u16, String, f32, f32, u8)> = skill_set
                .skills
                .iter()
                .map(|(skill_id, skill)| {
                    let id = crate::core::ecs::systems::skill::skill_id_to_u16(*skill_id);
                    let lock_state = match skill.lock_state {
                        SkillLockState::Up => 0,
                        SkillLockState::Down => 1,
                        SkillLockState::Locked => 2,
                    };
                    (id, skill.name.clone(), skill.value, skill.cap, lock_state)
                })
                .collect();

            let data = (skills_data, skill_set.total_cap, skill_set.max_total_cap);
            bincode::serialize(&data).unwrap_or_default()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let (skills_data, total_cap, max_total_cap): (Vec<(u16, String, f32, f32, u8)>, f32, f32) =
            bincode::deserialize(data)?;

        use std::collections::HashMap;
        let mut skills = HashMap::new();

        for (id, name, value, cap, lock_state) in skills_data {
            let skill_id = SkillId::from(id);
            let lock_state = match lock_state {
                0 => SkillLockState::Up,
                1 => SkillLockState::Down,
                2 => SkillLockState::Locked,
                _ => SkillLockState::Up,
            };

            skills.insert(
                skill_id,
                Skill {
                    id: skill_id,
                    name,
                    value,
                    cap,
                    lock_state,
                },
            );
        }

        world.entity_mut(entity).insert(SkillSet {
            skills,
            total_cap,
            max_total_cap,
        });

        Ok(())
    }
}

struct CharacterAppearanceSerializer;

impl ComponentSerializer for CharacterAppearanceSerializer {
    fn component_name(&self) -> &'static str {
        "CharacterAppearance"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<CharacterAppearance>(entity)
            .and_then(|appearance| bincode::serialize(appearance).ok())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let appearance: CharacterAppearance = bincode::deserialize(data)?;
        world.entity_mut(entity).insert(appearance);
        Ok(())
    }
}

struct PersistedPlayerItemsSerializer;

impl ComponentSerializer for PersistedPlayerItemsSerializer {
    fn component_name(&self) -> &'static str {
        "PersistedPlayerItems"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<PersistedPlayerItems>(entity)
            .and_then(|items| bincode::serialize(items).ok())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let items = decode_persisted_player_items(data)?;
        world.entity_mut(entity).insert(items);
        Ok(())
    }
}

struct PlayerProfileSerializer;

impl ComponentSerializer for PlayerProfileSerializer {
    fn component_name(&self) -> &'static str {
        "PlayerProfile"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<PlayerProfile>(entity)
            .and_then(|profile| bincode::serialize(&profile.body).ok())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let body: String = bincode::deserialize(data)?;
        world.entity_mut(entity).insert(PlayerProfile { body });
        Ok(())
    }
}

/// `PlayerVirtues` 組件的持久化格式（`[待確認規格]`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlayerVirtuesPersistData {
    version: u32,
    points: [i32; VIRTUE_COUNT],
}

struct PlayerVirtuesSerializer;

impl ComponentSerializer for PlayerVirtuesSerializer {
    fn component_name(&self) -> &'static str {
        "PlayerVirtues"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world.get::<PlayerVirtues>(entity).and_then(|virtues| {
            let payload = PlayerVirtuesPersistData {
                version: 1,
                points: virtues.to_points_array(),
            };
            bincode::serialize(&payload).ok()
        })
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let payload: PlayerVirtuesPersistData = bincode::deserialize(data)?;
        let config = VirtueConfig::default();
        let virtues = PlayerVirtues::from_points_array(payload.points, &config);
        world.entity_mut(entity).insert(virtues);
        Ok(())
    }
}

/// `ResurrectionQuota` 組件序列化器（每日免費復活日期持久化）。
struct ResurrectionQuotaSerializer;

impl ComponentSerializer for ResurrectionQuotaSerializer {
    fn component_name(&self) -> &'static str {
        "ResurrectionQuota"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<ResurrectionQuota>(entity)
            .and_then(|quota| bincode::serialize(quota).ok())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let quota: ResurrectionQuota = bincode::deserialize(data)?;
        world.entity_mut(entity).insert(quota);
        Ok(())
    }
}

/// `ReturnToTownQuota` 組件序列化器（自助回城每日額度持久化）。
struct ReturnToTownQuotaSerializer;

impl ComponentSerializer for ReturnToTownQuotaSerializer {
    fn component_name(&self) -> &'static str {
        "ReturnToTownQuota"
    }

    fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
        world
            .get::<ReturnToTownQuota>(entity)
            .and_then(|quota| bincode::serialize(quota).ok())
    }

    fn deserialize(&self, data: &[u8], entity: Entity, world: &mut World) -> PersistenceResult<()> {
        let quota: ReturnToTownQuota = bincode::deserialize(data)?;
        world.entity_mut(entity).insert(quota);
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct VersionedVendorComponentPayload<T> {
    #[serde(default = "default_vendor_persist_version")]
    version: u32,
    data: T,
}

fn default_vendor_persist_version() -> u32 {
    1
}

fn serialize_vendor_json_component<T: Serialize>(component: &T) -> Option<Vec<u8>> {
    let payload = VersionedVendorComponentPayload {
        version: 1,
        data: component,
    };
    serde_json::to_vec(&payload).ok()
}

fn deserialize_vendor_component<T>(data: &[u8]) -> PersistenceResult<T>
where
    T: serde::de::DeserializeOwned,
{
    if let Ok(payload) = serde_json::from_slice::<VersionedVendorComponentPayload<T>>(data) {
        return Ok(payload.data);
    }
    if let Ok(component) = serde_json::from_slice::<T>(data) {
        return Ok(component);
    }
    Ok(bincode::deserialize::<T>(data)?)
}

macro_rules! impl_vendor_json_serializer {
    ($struct_name:ident, $comp_ty:ty, $comp_name:literal) => {
        struct $struct_name;

        impl ComponentSerializer for $struct_name {
            fn component_name(&self) -> &'static str {
                $comp_name
            }

            fn serialize(&self, entity: Entity, world: &World) -> Option<Vec<u8>> {
                world
                    .get::<$comp_ty>(entity)
                    .and_then(serialize_vendor_json_component)
            }

            fn deserialize(
                &self,
                data: &[u8],
                entity: Entity,
                world: &mut World,
            ) -> PersistenceResult<()> {
                let component: $comp_ty = deserialize_vendor_component(data)?;
                world.entity_mut(entity).insert(component);
                Ok(())
            }
        }
    };
}

impl_vendor_json_serializer!(
    VendorShopContainersSerializer,
    VendorShopContainers,
    "VendorShopContainers"
);
impl_vendor_json_serializer!(
    VendorShopContainerSerializer,
    VendorShopContainer,
    "VendorShopContainer"
);
impl_vendor_json_serializer!(VendorBuyItemSerializer, VendorBuyItem, "VendorBuyItem");
impl_vendor_json_serializer!(
    VendorShopSyncStateSerializer,
    VendorShopSyncState,
    "VendorShopSyncState"
);

fn resolve_remapped_entity(
    world: &World,
    old_entity: Entity,
    entity_remap: &HashMap<u64, Entity>,
) -> Option<Entity> {
    if let Some(&mapped) = entity_remap.get(&old_entity.to_bits())
        && world.entities().contains(mapped)
    {
        return Some(mapped);
    }
    None
}

fn ensure_restored_item_serial_preserved(
    world: &mut World,
    entity: Entity,
    preferred_serial: Option<u32>,
) -> Option<u32> {
    let existing = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
        .filter(|&serial| serial >= 0x4000_0000);
    if let Some(serial) = existing {
        world.entity_mut(entity).insert(NetworkSerial::new(serial));
        return Some(serial);
    }

    let mut mapping = world.get_resource_mut::<EntityMappingManager>()?;
    if mapping.has_entity(entity) {
        mapping.unregister_entity(entity);
    }
    if let Some(pref) = preferred_serial
        && pref >= 0x4000_0000
        && mapping.get_entity(pref).is_none()
        && mapping.register_entity_with_serial(entity, pref)
    {
        drop(mapping);
        world.entity_mut(entity).insert(NetworkSerial::new(pref));
        return Some(pref);
    }

    let serial = mapping.allocate_item_serial()?;
    if mapping.register_entity_with_serial(entity, serial) {
        drop(mapping);
        world.entity_mut(entity).insert(NetworkSerial::new(serial));
        return Some(serial);
    }
    None
}

/// 實體自持久化還原至新 `World` 後，重映射商人商店購買層容器、子商品與玩家同步狀態中的 `Entity` 引用。
///
/// 同時補齊還原容器／商品所缺的結構組件（`Container`、`ItemLocation`、`ContainerPosition`、`NetworkSerial`），
/// 並在不覆蓋既有實體的前提下優先保留原序列號，清除無效過期同步條目以防撞號或洩漏。
pub fn remap_restored_vendor_shop_entities(
    world: &mut World,
    entity_remap: &HashMap<u64, Entity>,
) -> usize {
    let mut remapped_count = 0usize;

    let vendor_links: Vec<(Entity, VendorShopContainers)> = {
        let mut query = world.query::<(Entity, &VendorShopContainers)>();
        query.iter(world).map(|(e, c)| (e, *c)).collect()
    };

    let mut preferred_container_serials: HashMap<Entity, u32> = HashMap::new();
    for (vendor_ent, mut links) in vendor_links {
        let buy_ent = resolve_remapped_entity(world, links.shop_buy_container, entity_remap)
            .or_else(|| {
                (links.shop_buy_serial != 0)
                    .then(|| {
                        world
                            .get_resource::<EntityMappingManager>()
                            .and_then(|m| m.get_entity(links.shop_buy_serial))
                    })
                    .flatten()
            });
        let restock_ent =
            resolve_remapped_entity(world, links.shop_buy_restock_container, entity_remap).or_else(
                || {
                    (links.shop_buy_restock_serial != 0)
                        .then(|| {
                            world
                                .get_resource::<EntityMappingManager>()
                                .and_then(|m| m.get_entity(links.shop_buy_restock_serial))
                        })
                        .flatten()
                },
            );

        if let Some(buy_ent) = buy_ent {
            if links.shop_buy_serial != 0 {
                preferred_container_serials.insert(buy_ent, links.shop_buy_serial);
            }
            if let Some(serial) = ensure_restored_item_serial_preserved(
                world,
                buy_ent,
                (links.shop_buy_serial != 0).then_some(links.shop_buy_serial),
            ) {
                links.shop_buy_serial = serial;
            }
            links.shop_buy_container = buy_ent;
            remapped_count += 1;
        }
        if let Some(restock_ent) = restock_ent {
            if links.shop_buy_restock_serial != 0 {
                preferred_container_serials.insert(restock_ent, links.shop_buy_restock_serial);
            }
            if let Some(serial) = ensure_restored_item_serial_preserved(
                world,
                restock_ent,
                (links.shop_buy_restock_serial != 0).then_some(links.shop_buy_restock_serial),
            ) {
                links.shop_buy_restock_serial = serial;
            }
            links.shop_buy_restock_container = restock_ent;
            remapped_count += 1;
        }
        if let Ok(mut vendor_mut) = world.get_entity_mut(vendor_ent) {
            vendor_mut.insert(links);
        }
    }

    let container_links: Vec<(Entity, VendorShopContainer)> = {
        let mut query = world.query::<(Entity, &VendorShopContainer)>();
        query.iter(world).map(|(e, c)| (e, *c)).collect()
    };
    for (container_ent, mut link) in container_links {
        if let Some(new_vendor) = resolve_remapped_entity(world, link.vendor, entity_remap) {
            link.vendor = new_vendor;
            remapped_count += 1;
        }
        let pref = preferred_container_serials.get(&container_ent).copied();
        let _ = ensure_restored_item_serial_preserved(world, container_ent, pref);
        if let Ok(mut ent_mut) = world.get_entity_mut(container_ent) {
            ent_mut.insert(link);
            if ent_mut.get::<Container>().is_none() {
                ent_mut.insert(Container {
                    items: Vec::new(),
                    max_items: u16::MAX,
                    max_weight: u16::MAX,
                    current_weight: 0,
                    is_locked: false,
                });
            }
            ent_mut.insert(ItemLocation::Equipped {
                owner: link.vendor,
                layer: link.layer,
            });
        }
    }

    let buy_items: Vec<(Entity, VendorBuyItem)> = {
        let mut query = world.query::<(Entity, &VendorBuyItem)>();
        query.iter(world).map(|(e, b)| (e, *b)).collect()
    };
    let mut items_by_container: HashMap<Entity, Vec<(u32, Entity)>> = HashMap::new();
    for (item_ent, mut buy_item) in buy_items {
        if let Some(new_vendor) = resolve_remapped_entity(world, buy_item.vendor, entity_remap) {
            buy_item.vendor = new_vendor;
            remapped_count += 1;
        }
        if let Some(new_container) =
            resolve_remapped_entity(world, buy_item.container, entity_remap)
        {
            buy_item.container = new_container;
            remapped_count += 1;
        }
        let _ = ensure_restored_item_serial_preserved(world, item_ent, None);
        let sort_key = buy_item.catalog_serial;
        if let Ok(mut ent_mut) = world.get_entity_mut(item_ent) {
            ent_mut.insert(buy_item);
        }
        if world.entities().contains(buy_item.container) {
            items_by_container
                .entry(buy_item.container)
                .or_default()
                .push((sort_key, item_ent));
        }
    }

    for (container_ent, mut children) in items_by_container {
        children.sort_by_key(|(catalog_serial, ent)| (*catalog_serial, ent.to_bits()));
        let mut ordered = Vec::with_capacity(children.len());
        let mut total_weight = 0u16;
        for (idx, (_, item_ent)) in children.into_iter().enumerate() {
            if world.get::<ContainerPosition>(item_ent).is_none() {
                let (x, y) = vendor_shop_item_coords(idx);
                if let Ok(mut item_mut) = world.get_entity_mut(item_ent) {
                    item_mut.insert(ContainerPosition { x, y });
                }
            }
            let weight = world.get::<Item>(item_ent).map_or(0, |item| item.weight);
            total_weight = total_weight.saturating_add(weight);
            ordered.push(item_ent);
        }
        if let Some(mut container) = world.get_mut::<Container>(container_ent) {
            container.items = ordered;
            container.current_weight = total_weight;
        }
    }

    let sync_entities: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<VendorShopSyncState>>();
        query.iter(world).collect()
    };
    for player_ent in sync_entities {
        let Some(mut state) = world
            .get::<VendorShopSyncState>(player_ent)
            .cloned()
        else {
            continue;
        };
        let old_map = std::mem::take(&mut state.vendors);
        for (old_vendor, entry) in old_map {
            let mapped = resolve_remapped_entity(world, old_vendor, entity_remap).or_else(|| {
                (entry.vendor_serial != 0)
                    .then(|| {
                        world
                            .get_resource::<EntityMappingManager>()
                            .and_then(|m| m.get_entity(entry.vendor_serial))
                    })
                    .flatten()
            });
            if let Some(new_vendor) = mapped
                && world.get::<VendorShopContainers>(new_vendor).is_some()
            {
                state.vendors.insert(new_vendor, entry);
                remapped_count += 1;
            }
        }
        if let Ok(mut ent_mut) = world.get_entity_mut(player_ent) {
            ent_mut.insert(state);
        }
    }

    remapped_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Item, Player, Tag, Transform};
    use crate::core::ecs::systems::combat::{CombatState, CombatStats};
    use crate::core::ecs::systems::inventory::{EquipSlot, Equipment, Inventory};
    use crate::core::ecs::systems::skill::{Skill, SkillId, SkillLockState, SkillSet};

    use tempfile::tempdir;

    #[test]
    fn test_entity_repository_basic() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let entity = world.spawn((
            Transform::new(glam::Vec3::new(100.0, 200.0, 0.0), 0, 0),
            Player::new("test_account", "TestPlayer", 1),
            Tag::new("test_entity"),
        ));

        let entity_id = entity.id().to_bits();
        let result = repository.save_entity(entity.id(), &world);
        assert!(result.is_ok());

        assert!(repository.entity_exists(entity_id));

        let ids = repository.get_all_entity_ids().unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0], entity_id);

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let transform = new_world.get::<Transform>(loaded_entity).unwrap();
        assert_eq!(transform.position.x, 100.0);
        assert_eq!(transform.position.y, 200.0);

        let player = new_world.get::<Player>(loaded_entity).unwrap();
        assert_eq!(player.account_name, "test_account");
        assert_eq!(player.character_name, "TestPlayer");

        let tag = new_world.get::<Tag>(loaded_entity).unwrap();
        assert_eq!(tag.0, "test_entity");

        repository.delete_entity(entity_id).unwrap();
        assert!(!repository.entity_exists(entity_id));
    }

    #[test]
    fn test_batch_save() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();
        let mut entity_ids = Vec::new();

        for i in 0..5 {
            let entity = world.spawn((
                Transform::new(glam::Vec3::new(i as f32 * 10.0, 0.0, 0.0), 0, 0),
                Tag::new(&format!("entity_{}", i)),
            ));
            entity_ids.push(entity.id());
        }

        let result = repository.save_entities(&entity_ids, &world);
        assert!(result.is_ok());

        let ids = repository.get_all_entity_ids().unwrap();
        assert_eq!(ids.len(), 5);
    }

    #[test]
    fn test_component_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let entity = world.spawn(Item::new(0x1234, "Test Sword"));
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let item = new_world.get::<Item>(loaded_entity).unwrap();
        assert_eq!(item.item_id, 0x1234);
        assert_eq!(item.name, "Test Sword");
    }

    #[test]
    fn test_combat_stats_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let combat_stats = CombatStats {
            strength: 50,
            dexterity: 40,
            intelligence: 30,
            hit_points: 75,
            max_hit_points: 100,
            mana: 60,
            max_mana: 80,
            stamina: 90,
            max_stamina: 120,
            ..Default::default()
        };

        let entity = world.spawn(combat_stats);
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let loaded_stats = new_world.get::<CombatStats>(loaded_entity).unwrap();
        assert_eq!(loaded_stats.strength, 50);
        assert_eq!(loaded_stats.dexterity, 40);
        assert_eq!(loaded_stats.intelligence, 30);
        assert_eq!(loaded_stats.hit_points, 75);
        assert_eq!(loaded_stats.max_hit_points, 100);
        assert_eq!(loaded_stats.mana, 60);
        assert_eq!(loaded_stats.max_mana, 80);
        assert_eq!(loaded_stats.stamina, 90);
        assert_eq!(loaded_stats.max_stamina, 120);
    }

    #[test]
    fn test_combat_state_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let combat_state = CombatState {
            in_combat: true,
            combat_target: Some(Entity::from_bits(12345)),
            last_attack_time: std::time::Instant::now(),
            attack_cooldown: std::time::Duration::from_millis(1500),
            combat_start_time: Some(std::time::Instant::now()),
        };

        let entity = world.spawn(combat_state);
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let loaded_state = new_world.get::<CombatState>(loaded_entity).unwrap();
        assert!(loaded_state.in_combat);
        assert_eq!(loaded_state.combat_target.unwrap().to_bits(), 12345);
        assert_eq!(loaded_state.attack_cooldown.as_millis(), 1500);
    }

    #[test]
    fn test_inventory_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let mut inventory = Inventory::new(20, 100);
        inventory.add_item(Entity::from_bits(1001), 10);
        inventory.add_item(Entity::from_bits(1002), 20);
        inventory.add_gold(500);

        let entity = world.spawn(inventory);
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let loaded_inventory = new_world.get::<Inventory>(loaded_entity).unwrap();
        assert_eq!(loaded_inventory.items.len(), 2);
        assert_eq!(loaded_inventory.items[0].to_bits(), 1001);
        assert_eq!(loaded_inventory.items[1].to_bits(), 1002);
        assert_eq!(loaded_inventory.gold, 500);
        assert_eq!(loaded_inventory.max_slots, 20);
        assert_eq!(loaded_inventory.max_weight, 100);
        assert_eq!(loaded_inventory.current_weight, 30);
    }

    #[test]
    fn test_equipment_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let mut equipment = Equipment::default();
        equipment.equip(EquipSlot::Head, Entity::from_bits(2001));
        equipment.equip(EquipSlot::MainHand, Entity::from_bits(2002));
        equipment.equip(EquipSlot::Ring1, Entity::from_bits(2003));

        let entity = world.spawn(equipment);
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let loaded_equipment = new_world.get::<Equipment>(loaded_entity).unwrap();
        assert_eq!(loaded_equipment.slots.len(), 3);
        assert_eq!(
            loaded_equipment
                .get_equipped(EquipSlot::Head)
                .unwrap()
                .to_bits(),
            2001
        );
        assert_eq!(
            loaded_equipment
                .get_equipped(EquipSlot::MainHand)
                .unwrap()
                .to_bits(),
            2002
        );
        assert_eq!(
            loaded_equipment
                .get_equipped(EquipSlot::Ring1)
                .unwrap()
                .to_bits(),
            2003
        );
    }

    #[test]
    fn test_skill_set_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        use std::collections::HashMap;
        let mut skills = HashMap::new();

        skills.insert(
            SkillId::Swordsmanship,
            Skill {
                id: SkillId::Swordsmanship,
                name: "Swordsmanship".to_string(),
                value: 75.5,
                cap: 100.0,
                lock_state: SkillLockState::Up,
            },
        );

        skills.insert(
            SkillId::Tactics,
            Skill {
                id: SkillId::Tactics,
                name: "Tactics".to_string(),
                value: 60.0,
                cap: 100.0,
                lock_state: SkillLockState::Down,
            },
        );

        skills.insert(
            SkillId::Anatomy,
            Skill {
                id: SkillId::Anatomy,
                name: "Anatomy".to_string(),
                value: 45.0,
                cap: 100.0,
                lock_state: SkillLockState::Locked,
            },
        );

        let skill_set = SkillSet {
            skills,
            total_cap: 720.0,
            max_total_cap: 720.0,
        };

        let entity = world.spawn(skill_set);
        let entity_id = entity.id().to_bits();

        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        let loaded_skill_set = new_world.get::<SkillSet>(loaded_entity).unwrap();
        assert_eq!(loaded_skill_set.skills.len(), 3);
        assert_eq!(loaded_skill_set.total_cap, 720.0);
        assert_eq!(loaded_skill_set.max_total_cap, 720.0);

        let swordsmanship = loaded_skill_set
            .skills
            .get(&SkillId::Swordsmanship)
            .unwrap();
        assert_eq!(swordsmanship.name, "Swordsmanship");
        assert_eq!(swordsmanship.value, 75.5);
        assert_eq!(swordsmanship.cap, 100.0);
        assert!(matches!(swordsmanship.lock_state, SkillLockState::Up));

        let tactics = loaded_skill_set.skills.get(&SkillId::Tactics).unwrap();
        assert!(matches!(tactics.lock_state, SkillLockState::Down));

        let anatomy = loaded_skill_set.skills.get(&SkillId::Anatomy).unwrap();
        assert!(matches!(anatomy.lock_state, SkillLockState::Locked));
    }

    #[test]
    fn test_multiple_components_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();

        let combat_stats = CombatStats {
            strength: 50,
            dexterity: 40,
            intelligence: 30,
            hit_points: 75,
            max_hit_points: 100,
            mana: 60,
            max_mana: 80,
            stamina: 90,
            max_stamina: 120,
            ..Default::default()
        };

        let mut inventory = Inventory::new(20, 150);
        inventory.add_gold(1000);

        let mut equipment = Equipment::default();
        equipment.equip(EquipSlot::MainHand, Entity::from_bits(3001));

        let entity = world.spawn((
            Transform::new(glam::Vec3::new(500.0, 600.0, 0.0), 0, 0),
            combat_stats,
            inventory,
            equipment,
            Player::new("test_account", "TestPlayer", 1),
            Tag::new("test_entity_with_multiple_components"),
        ));

        let entity_id = entity.id().to_bits();
        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();

        assert!(new_world.get::<Transform>(loaded_entity).is_some());
        assert!(new_world.get::<CombatStats>(loaded_entity).is_some());
        assert!(new_world.get::<Inventory>(loaded_entity).is_some());
        assert!(new_world.get::<Equipment>(loaded_entity).is_some());
        assert!(new_world.get::<Player>(loaded_entity).is_some());
        assert!(new_world.get::<Tag>(loaded_entity).is_some());

        let transform = new_world.get::<Transform>(loaded_entity).unwrap();
        assert_eq!(transform.position.x, 500.0);
        assert_eq!(transform.position.y, 600.0);

        let combat_stats = new_world.get::<CombatStats>(loaded_entity).unwrap();
        assert_eq!(combat_stats.hit_points, 75);

        let inventory = new_world.get::<Inventory>(loaded_entity).unwrap();
        assert_eq!(inventory.gold, 1000);

        let equipment = new_world.get::<Equipment>(loaded_entity).unwrap();
        assert_eq!(
            equipment
                .get_equipped(EquipSlot::MainHand)
                .unwrap()
                .to_bits(),
            3001
        );

        let player = new_world.get::<Player>(loaded_entity).unwrap();
        assert_eq!(player.character_name, "TestPlayer");

        let tag = new_world.get::<Tag>(loaded_entity).unwrap();
        assert_eq!(tag.0, "test_entity_with_multiple_components");
    }

    #[test]
    fn test_character_appearance_serialization() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();
        let appearance = CharacterAppearance {
            female: true,
            race: 1,
            body_type: 0x025E,
            skin_hue: 0x0401,
            hair_style: 0x2FCD,
            hair_hue: 0x0455,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            profession: 2,
            shirt_hue: 0x0123,
            pants_hue: 0x0456,
        };

        let entity = world.spawn(appearance);
        let entity_id = entity.id().to_bits();
        repository.save_entity(entity.id(), &world).unwrap();

        let mut new_world = World::new();
        let loaded_entity = repository.load_entity(entity_id, &mut new_world).unwrap();
        let loaded = new_world
            .get::<CharacterAppearance>(loaded_entity)
            .copied()
            .expect("應還原 CharacterAppearance");
        assert_eq!(loaded, appearance);
    }

    #[test]
    fn test_persisted_player_items_and_profile_serialization() {
        use crate::core::ecs::components::{PersistedBackpackItem, PersistedEquippedItem};

        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();
        let items = PersistedPlayerItems {
            equipped: vec![PersistedEquippedItem {
                layer: 0x05,
                item: Item {
                    item_id: 0x1517,
                    amount: 1,
                    weight: 1,
                    color: 0x0150,
                    name: "Shirt".to_string(),
                    ..Item::default()
                },
                serial: Some(0x4000_0101),
                spellbook: None,
            }],
            backpack: vec![PersistedBackpackItem {
                item: Item {
                    item_id: 0x0EED,
                    amount: 75,
                    weight: 1,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                container_x: Some(42),
                container_y: Some(64),
                serial: Some(0x4000_0102),
                spellbook: None,
            }],
            bank_box: Vec::new(),
        };
        let profile = PlayerProfile {
            body: "Veteran Adventurer".to_string(),
        };

        let e_full = world.spawn((items.clone(), profile.clone())).id();
        let full_id = 9001u64;
        let full_snap = snapshot_entity_with_defaults(e_full, full_id, &world)
            .expect("應產生完整玩家物品與簡介快照");
        repository.save_entity_data(&full_snap).unwrap();

        let empty_items = PersistedPlayerItems::default();
        let e_empty = world.spawn(empty_items.clone()).id();
        let empty_id = 9002u64;
        let empty_snap = snapshot_entity_with_defaults(e_empty, empty_id, &world)
            .expect("應產生空背包玩家物品快照");
        repository.save_entity_data(&empty_snap).unwrap();

        let mut new_world = World::new();
        let loaded_full = repository.load_entity(full_id, &mut new_world).unwrap();
        assert_eq!(
            new_world.get::<PersistedPlayerItems>(loaded_full),
            Some(&items)
        );
        assert_eq!(new_world.get::<PlayerProfile>(loaded_full), Some(&profile));

        let loaded_empty = repository.load_entity(empty_id, &mut new_world).unwrap();
        assert_eq!(
            new_world.get::<PersistedPlayerItems>(loaded_empty),
            Some(&empty_items)
        );
    }

    #[test]
    fn test_player_notoriety_persistence_roundtrip_and_clamping() {
        use crate::core::ecs::components::{
            FAME_MAX, FAME_MIN, KARMA_MAX, KARMA_MIN, MURDER_COUNTS_MAX,
        };

        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();
        let mut player = Player {
            account_name: "acc_notoriety".to_string(),
            character_name: "NotorietyTester".to_string(),
            player_id: 777,
            ..Default::default()
        };
        player.set_fame(12_345);
        player.set_karma(-8_765);
        player.set_murder_counts(7);
        player.set_criminal(true);

        let entity = world.spawn(player).id();
        let entity_id = entity.to_bits();
        repository.save_entity(entity, &world).unwrap();

        let mut loaded_world = World::new();
        let loaded_entity = repository
            .load_entity(entity_id, &mut loaded_world)
            .unwrap();
        let loaded_player = loaded_world.get::<Player>(loaded_entity).unwrap();
        assert_eq!(loaded_player.fame(), 12_345);
        assert_eq!(loaded_player.karma(), -8_765);
        assert_eq!(loaded_player.murder_counts(), 7);
        assert!(loaded_player.is_criminal());

        // 驗證超出上下限的極端欄位在存檔與讀檔後仍被強制限制在合法區間內
        let extreme_entity = world
            .spawn(Player {
                account_name: "acc_extreme".to_string(),
                character_name: "ExtremeTester".to_string(),
                player_id: 778,
                fame: i32::MAX,
                karma: i32::MIN,
                murder_counts: u32::MAX,
                criminal: false,
                ..Default::default()
            })
            .id();
        let extreme_id = extreme_entity.to_bits();
        repository.save_entity(extreme_entity, &world).unwrap();

        let loaded_extreme = repository
            .load_entity(extreme_id, &mut loaded_world)
            .unwrap();
        let extreme_player = loaded_world.get::<Player>(loaded_extreme).unwrap();
        assert_eq!(extreme_player.fame(), FAME_MAX);
        assert_eq!(extreme_player.karma(), KARMA_MIN);
        assert_eq!(extreme_player.murder_counts(), MURDER_COUNTS_MAX);
        assert!(!extreme_player.is_criminal());

        // 驗證負值 Fame 與正極端 Karma 也會被正確夾緊
        let extreme_entity2 = world
            .spawn(Player {
                account_name: "acc_extreme2".to_string(),
                character_name: "ExtremeTester2".to_string(),
                player_id: 779,
                fame: -500,
                karma: i32::MAX,
                murder_counts: 0,
                criminal: true,
                ..Default::default()
            })
            .id();
        let extreme_id2 = extreme_entity2.to_bits();
        repository.save_entity(extreme_entity2, &world).unwrap();

        let loaded_extreme2 = repository
            .load_entity(extreme_id2, &mut loaded_world)
            .unwrap();
        let extreme_player2 = loaded_world.get::<Player>(loaded_extreme2).unwrap();
        assert_eq!(extreme_player2.fame(), FAME_MIN);
        assert_eq!(extreme_player2.karma(), KARMA_MAX);
        assert_eq!(extreme_player2.murder_counts(), 0);
        assert!(extreme_player2.is_criminal());
    }

    #[test]
    fn test_player_stat_cap_and_lock_persistence_roundtrip() {
        let temp_dir = tempdir().unwrap();
        let repository = EntityRepository::open(temp_dir.path().join("entities.sqlite")).unwrap();

        let mut world = World::new();
        let player = Player {
            account_name: "acc_stats".to_string(),
            character_name: "StatTester".to_string(),
            player_id: 888,
            stat_cap: 230,
            stat_max: 110,
            strength_lock: StatLockState::Down,
            dexterity_lock: StatLockState::Locked,
            intelligence_lock: StatLockState::Up,
            ..Default::default()
        };
        let entity = world.spawn(player).id();
        let entity_id = entity.to_bits();
        repository.save_entity(entity, &world).unwrap();

        let mut loaded_world = World::new();
        let loaded_entity = repository
            .load_entity(entity_id, &mut loaded_world)
            .unwrap();
        let loaded_player = loaded_world.get::<Player>(loaded_entity).unwrap();
        assert_eq!(loaded_player.stat_cap, 230);
        assert_eq!(loaded_player.stat_max, 110);
        assert_eq!(loaded_player.strength_lock, StatLockState::Down);
        assert_eq!(loaded_player.dexterity_lock, StatLockState::Locked);
        assert_eq!(loaded_player.intelligence_lock, StatLockState::Up);
    }

    #[test]
    fn test_player_old_v2_snapshot_falls_back_to_default_stats() {
        let mut world = World::new();
        let legacy = PlayerPersistData {
            account_name: "acc_legacy".to_string(),
            character_name: "LegacyTester".to_string(),
            player_id: 889,
            hit_points: 70,
            max_hit_points: 70,
            mana: 40,
            max_mana: 40,
            stamina: 30,
            max_stamina: 30,
            strength: 40,
            dexterity: 30,
            intelligence: 20,
            skills: Vec::new(),
            backpack_capacity: 180,
            current_weight: 0,
            in_combat: false,
            tithing_points: 0,
            karma: 0,
            fame: 0,
            followers: 0,
            followers_max: crate::core::ecs::components::DEFAULT_FOLLOWERS_MAX,
            murder_counts: 0,
            criminal: false,
        };
        let bytes = bincode::serialize(&legacy).unwrap();
        let entity = world.spawn_empty().id();

        PlayerSerializer
            .deserialize(&bytes, entity, &mut world)
            .unwrap();
        let loaded = world.get::<Player>(entity).unwrap();
        assert_eq!(loaded.strength, 40);
        assert_eq!(loaded.stat_cap, DEFAULT_STAT_CAP);
        assert_eq!(loaded.stat_max, DEFAULT_STAT_MAX);
        assert_eq!(loaded.strength_lock, StatLockState::Up);
    }

    #[test]
    fn test_player_virtues_save_reload_and_reopen() {
        use crate::core::ecs::systems::virtues::{Virtue, VirtueTier};

        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("virtues.sqlite");
        let config = VirtueConfig::default();

        let mut world = World::new();
        let mut virtues = PlayerVirtues::with_config(&config);
        let expected_points = [0, 4_000, 10_000, 20_000, 25_000, 1_500, 12_345, 22_222];
        for (virtue, pts) in Virtue::ALL.into_iter().zip(expected_points) {
            virtues.set_points(virtue, pts, &config);
        }

        let entity = world
            .spawn((Player::new("virtue_acc", "VirtueHero", 0x9001), virtues))
            .id();
        let entity_id = entity.to_bits();

        {
            let repository = EntityRepository::open(&db_path).unwrap();
            repository.save_entity(entity, &world).unwrap();
        }

        // 重新開啟資料庫模擬服務端重啟後還原
        let reopened_repo = EntityRepository::open(&db_path).unwrap();
        let mut restored_world = World::new();
        let restored_entity = reopened_repo
            .load_entity(entity_id, &mut restored_world)
            .unwrap();

        let restored_virtues = restored_world
            .get::<PlayerVirtues>(restored_entity)
            .expect("重載後應保留 PlayerVirtues 組件");

        for (virtue, pts) in Virtue::ALL.into_iter().zip(expected_points) {
            assert_eq!(restored_virtues.points(virtue), pts);
        }
        assert_eq!(
            restored_virtues.tier(Virtue::Honesty, &config),
            VirtueTier::None
        );
        assert_eq!(
            restored_virtues.tier(Virtue::Compassion, &config),
            VirtueTier::Seeker
        );
        assert_eq!(
            restored_virtues.tier(Virtue::Valor, &config),
            VirtueTier::Follower
        );
        assert_eq!(
            restored_virtues.tier(Virtue::Justice, &config),
            VirtueTier::Knight
        );
        assert_eq!(
            restored_virtues.tier(Virtue::Sacrifice, &config),
            VirtueTier::Knight
        );
    }

    #[test]
    fn test_vendor_shop_components_registered_and_roundtrip_with_remap() {
        use crate::core::ecs::components::{SyncedVendorShopEntry, SyncedVendorShopItemSnapshot};
        use crate::core::item_network::layer;

        let serializers = default_component_serializers();
        for name in [
            "VendorShopContainers",
            "VendorShopContainer",
            "VendorBuyItem",
            "VendorShopSyncState",
        ] {
            assert!(
                serializers.contains_key(name),
                "default_component_serializers 應註冊 {name}"
            );
        }

        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("vendor_shop.sqlite");

        let mut world = World::new();
        let vendor = world.spawn((Tag::new("Blacksmith"), Transform::default())).id();
        let buy_container = world
            .spawn(Item {
                item_id: 0x2AF8,
                amount: 1,
                movable: false,
                name: "Vendor Shop Buy".to_string(),
                ..Item::default()
            })
            .id();
        let restock_container = world
            .spawn(Item {
                item_id: 0x2AF8,
                amount: 1,
                movable: false,
                name: "Vendor Shop Buy Restock".to_string(),
                ..Item::default()
            })
            .id();
        let buy_item = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 5,
                    weight: 1,
                    value: 15,
                    movable: false,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                VendorBuyItem {
                    vendor,
                    container: buy_container,
                    layer: layer::SHOP_BUY,
                    price: 15,
                    hue: 0,
                    catalog_serial: 0x1000_0001,
                },
            ))
            .id();
        world.entity_mut(buy_container).insert(VendorShopContainer {
            vendor,
            layer: layer::SHOP_BUY,
        });
        world
            .entity_mut(restock_container)
            .insert(VendorShopContainer {
                vendor,
                layer: layer::SHOP_BUY_RESTOCK,
            });
        world.entity_mut(vendor).insert(VendorShopContainers {
            shop_buy_container: buy_container,
            shop_buy_serial: 0x4000_0101,
            shop_buy_restock_container: restock_container,
            shop_buy_restock_serial: 0x4000_0102,
        });

        let mut sync_state = VendorShopSyncState::default();
        sync_state.vendors.insert(
            vendor,
            SyncedVendorShopEntry {
                session_id: 9,
                vendor_serial: 0x0100_0010,
                shop_buy_serial: 0x4000_0101,
                shop_buy_restock_serial: 0x4000_0102,
                buy_items: vec![SyncedVendorShopItemSnapshot {
                    serial: 0x4000_0103,
                    item_id: 0x0F51,
                    amount: 5,
                    x: 1,
                    y: 20,
                    hue: 0,
                }],
                restock_items: Vec::new(),
            },
        );
        let player = world
            .spawn((Player::new("acc_shop", "Buyer", 1), sync_state))
            .id();

        let vendor_id = vendor.to_bits();
        let buy_id = buy_container.to_bits();
        let restock_id = restock_container.to_bits();
        let item_id = buy_item.to_bits();
        let player_id = player.to_bits();
        {
            let repo = EntityRepository::open(&db_path).unwrap();
            for ent in [vendor, buy_container, restock_container, buy_item, player] {
                repo.save_entity(ent, &world).unwrap();
            }
        }

        let reopened = EntityRepository::open(&db_path).unwrap();
        let mut restored_world = World::new();
        restored_world.insert_resource(EntityMappingManager::new());

        // 預先佔用一個無關實體，迫使還原實體獲得與原 World 不同的 Entity 句柄
        let _spacer = restored_world.spawn_empty().id();
        let new_vendor = reopened
            .load_entity(vendor_id, &mut restored_world)
            .unwrap();
        let new_buy = reopened
            .load_entity(buy_id, &mut restored_world)
            .unwrap();
        let new_restock = reopened
            .load_entity(restock_id, &mut restored_world)
            .unwrap();
        let new_item = reopened
            .load_entity(item_id, &mut restored_world)
            .unwrap();
        let new_player = reopened
            .load_entity(player_id, &mut restored_world)
            .unwrap();

        let entity_remap = HashMap::from([
            (vendor_id, new_vendor),
            (buy_id, new_buy),
            (restock_id, new_restock),
            (item_id, new_item),
            (player_id, new_player),
        ]);
        let remapped = remap_restored_vendor_shop_entities(&mut restored_world, &entity_remap);
        assert!(remapped > 0);

        let restored_links = restored_world
            .get::<VendorShopContainers>(new_vendor)
            .expect("應還原 VendorShopContainers");
        assert_eq!(restored_links.shop_buy_container, new_buy);
        assert_eq!(restored_links.shop_buy_serial, 0x4000_0101);
        assert_eq!(restored_links.shop_buy_restock_container, new_restock);
        assert_eq!(restored_links.shop_buy_restock_serial, 0x4000_0102);

        assert_eq!(
            restored_world.get::<VendorShopContainer>(new_buy),
            Some(&VendorShopContainer {
                vendor: new_vendor,
                layer: layer::SHOP_BUY,
            })
        );
        assert_eq!(
            restored_world
                .get::<Container>(new_buy)
                .map(|c| c.items.as_slice()),
            Some(&[new_item][..])
        );
        assert_eq!(
            restored_world.get::<VendorBuyItem>(new_item),
            Some(&VendorBuyItem {
                vendor: new_vendor,
                container: new_buy,
                layer: layer::SHOP_BUY,
                price: 15,
                hue: 0,
                catalog_serial: 0x1000_0001,
            })
        );

        let restored_sync = restored_world
            .get::<VendorShopSyncState>(new_player)
            .expect("應還原 VendorShopSyncState");
        assert!(restored_sync.vendors.contains_key(&new_vendor));
        assert!(!restored_sync.vendors.contains_key(&vendor));
    }

    #[test]
    fn test_vendor_shop_legacy_and_partial_payload_compatibility() {
        let mut world = World::new();
        let ent = world.spawn_empty().id();
        let serializers = default_component_serializers();

        // 1. 舊版無 version 包裝的裸 JSON 應能成功還原
        serializers["VendorShopContainers"]
            .deserialize(br#"{"shop_buy_serial":1073742000}"#, ent, &mut world)
            .expect("舊版裸 JSON 應相容");
        let links = world.get::<VendorShopContainers>(ent).unwrap();
        assert_eq!(links.shop_buy_serial, 1073742000);
        assert_eq!(links.shop_buy_container, Entity::PLACEHOLDER);

        // 2. Bincode 舊格式亦能成功回退解碼
        let raw_link = VendorShopContainer {
            vendor: Entity::PLACEHOLDER,
            layer: 0x1B,
        };
        let encoded = bincode::serialize(&raw_link).unwrap();
        serializers["VendorShopContainer"]
            .deserialize(&encoded, ent, &mut world)
            .expect("Bincode 舊格式應相容");
        assert_eq!(world.get::<VendorShopContainer>(ent), Some(&raw_link));
    }
}
