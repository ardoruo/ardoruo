use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};

use super::inventory::{EquipSlot, ItemWeight, Stackable};
use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::Corpse;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionLink, is_within_aoi,
};
use crate::network::codec::UoPacket;
use bevy_time::Time;
use tracing::{debug, trace};

#[derive(Component, Debug, Clone)]
pub struct ItemData {
    pub item_id: u16,
    pub name: String,
    pub description: String,
    pub base_value: u32,
    pub item_type: ItemType,
    pub rarity: ItemRarity,
    pub level_requirement: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemType {
    Weapon,
    Armor,
    Shield,
    Accessory,
    Consumable,
    Material,
    Quest,
    Currency,
    Container,
    Misc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemRarity {
    #[default]
    Common,
    Uncommon,
    Rare,
    Epic,
    Legendary,
    Artifact,
}

#[derive(Component, Debug, Clone)]
pub struct WeaponStats {
    pub min_damage: u16,
    pub max_damage: u16,
    pub attack_speed: f32,
    pub weapon_type: WeaponType,
    pub range: u8,
    pub damage_bonus: i16,
    pub hit_chance_bonus: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeaponType {
    Sword,
    Axe,
    Mace,
    Spear,
    Bow,
    Crossbow,
    Staff,
    Dagger,
    Fist,
    Throwing,
}

impl Default for WeaponStats {
    fn default() -> Self {
        Self {
            min_damage: 1,
            max_damage: 5,
            attack_speed: 1.0,
            weapon_type: WeaponType::Sword,
            range: 1,
            damage_bonus: 0,
            hit_chance_bonus: 0,
        }
    }
}

impl WeaponStats {
    pub fn average_damage(&self) -> f32 {
        (self.min_damage + self.max_damage) as f32 / 2.0
    }

    pub fn dps(&self) -> f32 {
        self.average_damage() * self.attack_speed
    }
}

#[derive(Component, Debug, Clone)]
pub struct ArmorStats {
    pub physical_resistance: u16,
    pub magical_resistance: u16,
    pub armor_type: ArmorType,
    pub slot: ArmorSlot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmorType {
    Cloth,
    Leather,
    Chain,
    Plate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmorSlot {
    Head,
    Chest,
    Arms,
    Hands,
    Legs,
    Feet,
    Cloak,
}

impl Default for ArmorStats {
    fn default() -> Self {
        Self {
            physical_resistance: 0,
            magical_resistance: 0,
            armor_type: ArmorType::Cloth,
            slot: ArmorSlot::Chest,
        }
    }
}

#[derive(Component, Debug, Clone)]
pub struct Durability {
    pub current: u16,
    pub max: u16,
}

impl Default for Durability {
    fn default() -> Self {
        Self {
            current: 100,
            max: 100,
        }
    }
}

impl Durability {
    pub fn new(max: u16) -> Self {
        Self { current: max, max }
    }

    pub fn is_broken(&self) -> bool {
        self.current == 0
    }

    pub fn damage(&mut self, amount: u16) {
        self.current = self.current.saturating_sub(amount);
    }

    pub fn repair(&mut self, amount: u16) {
        self.current = (self.current + amount).min(self.max);
    }

    pub fn degrade_over_time(&mut self, delta: Duration) {
        let degradation_rate = 0.1;
        let degradation_amount = (degradation_rate * delta.as_secs_f32()) as u16;

        if degradation_amount > 0 {
            self.damage(degradation_amount);
        }
    }

    pub fn repair_full(&mut self) {
        self.current = self.max;
    }

    pub fn percentage(&self) -> f32 {
        if self.max == 0 {
            return 0.0;
        }
        self.current as f32 / self.max as f32 * 100.0
    }
}

#[derive(Component, Debug, Clone)]
pub struct Consumable {
    pub effect_type: ConsumableEffect,
    pub effect_value: i32,
    pub duration_seconds: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumableEffect {
    HealHealth,
    HealMana,
    HealStamina,
    BuffStrength,
    BuffDexterity,
    BuffIntelligence,
    Cure,
    Poison,
    Teleport,
}

/// 依 `item_id` 查詢預設消耗品效果規格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumableItemSpec {
    pub effect_type: ConsumableEffect,
    pub potency: u16,
    pub message: &'static str,
}

/// 依 UO `item_id` 對應藥水／食物消耗品效果；非消耗品回傳 `None`。
pub fn consumable_spec_by_item_id(item_id: u16) -> Option<ConsumableItemSpec> {
    match item_id {
        0x0F06 => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::BuffStrength,
            potency: 0,
            message: "你喝下夜視藥水。",
        }),
        0x0F07 => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::Cure,
            potency: 100,
            message: "你喝下解毒藥水。",
        }),
        0x0F08 => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::BuffDexterity,
            potency: 10,
            message: "你喝下敏捷藥水。",
        }),
        0x0F09 => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::BuffStrength,
            potency: 10,
            message: "你喝下力量藥水。",
        }),
        0x0F0A => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::Poison,
            potency: 3,
            message: "你喝下毒藥水。",
        }),
        0x0F0B => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::HealStamina,
            potency: 35,
            message: "你喝下活力藥水。",
        }),
        0x0F0C => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::HealHealth,
            potency: 30,
            message: "你喝下治療藥水。",
        }),
        0x097B | 0x097D | 0x097E | 0x098C | 0x09B7 | 0x09D0 | 0x09EB | 0x09F1 | 0x09F2
        | 0x103B | 0x1041 | 0x160A => Some(ConsumableItemSpec {
            effect_type: ConsumableEffect::HealStamina,
            potency: 20,
            message: "你吃下了食物。",
        }),
        _ => None,
    }
}

#[derive(Component, Debug, Clone)]
pub struct Equippable {
    pub slot: EquipSlot,
    pub stat_bonuses: StatBonuses,
}

#[derive(Debug, Clone, Default)]
pub struct StatBonuses {
    pub strength: i16,
    pub dexterity: i16,
    pub intelligence: i16,
    pub hit_points: i16,
    pub mana: i16,
    pub stamina: i16,
}

#[derive(Component, Debug, Clone)]
pub struct OnGround {
    pub position: (f32, f32),
    pub map_id: u8,
    pub dropped_at: Instant,
}

#[derive(Component, Debug, Clone)]
pub struct InContainer {
    pub container: Entity,
}

#[derive(Component, Debug, Clone)]
pub struct Equipped {
    pub owner: Entity,
    pub slot: EquipSlot,
}

#[allow(clippy::too_many_arguments)]
pub fn item_decay_system(
    mut commands: Commands,
    items: Query<
        (
            Entity,
            &OnGround,
            Option<&Item>,
            Option<&Transform>,
            Option<&crate::core::ecs::systems::housing_items::HouseLockdownComponent>,
            Option<&crate::core::gm_build::LockedBuilding>,
        ),
        Without<Corpse>,
    >,
    observers: Query<(&Transform, &SessionLink), With<Player>>,
    decay_config: Option<Res<ItemDecayConfig>>,
    mut mapping: Option<ResMut<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
    persistence: Option<Res<PersistenceSystem>>,
) {
    let (decay_time, protected_items) = match decay_config.as_deref() {
        Some(config) => (config.decay_seconds, config.protected_items.as_slice()),
        None => (300.0, &[][..]),
    };
    // 0 或非正有限值表示停用地面物品自動回收
    if !decay_time.is_finite() || decay_time <= 0.0 {
        return;
    }

    for (entity, on_ground, item_opt, transform_opt, lockdown, locked) in items.iter() {
        // `T-04-04`：房屋 Lockdown 物品豁免自然腐化。
        if lockdown.is_some() {
            continue;
        }
        // `GM-17`：`[lock`／`[freeze` 永久鎖定建築組件不參與 Decay。
        if locked.is_some() {
            continue;
        }
        // 不可移動物件（靜態裝飾、固定容器等）與受保護物品清單不參與 Decay。
        if item_opt.is_some_and(|item| !item.movable || protected_items.contains(&item.item_id)) {
            continue;
        }
        if on_ground.dropped_at.elapsed().as_secs_f32() >= decay_time {
            let serial = mapping
                .as_deref_mut()
                .and_then(|m| m.unregister_entity(entity));

            if let (Some(serial), Some(bridge)) = (serial, bridge.as_deref_mut()) {
                bridge.forget_entity_visibility(entity, serial);
                let (map_id, cx, cy) = match transform_opt {
                    Some(tf) => (
                        tf.map_id,
                        tf.position.x.round() as i32,
                        tf.position.y.round() as i32,
                    ),
                    None => (
                        on_ground.map_id,
                        on_ground.position.0.round() as i32,
                        on_ground.position.1.round() as i32,
                    ),
                };
                let packet = UoPacket::DeleteObject { serial };
                for (obs_tf, obs_link) in observers.iter() {
                    if obs_tf.map_id != map_id {
                        continue;
                    }
                    let ox = obs_tf.position.x.round() as i32;
                    let oy = obs_tf.position.y.round() as i32;
                    if is_within_aoi(ox, oy, cx, cy, DEFAULT_AOI_VIEW_RADIUS) {
                        let _ = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendPacket(packet.clone()),
                        );
                    }
                }
            }

            commands.entity(entity).despawn();

            trace!(
                entity_id = entity.to_bits(),
                decay_seconds = decay_time,
                "item_decay_system despawned item"
            );

            if let Some(worker) = persistence
                .as_ref()
                .and_then(|ps| ps.snapshot_worker.as_ref())
                && let Err(err) = worker.try_send_delete(entity.to_bits())
            {
                debug!(
                    "派發地面腐朽物品持久化刪除失敗 (id={}): {}",
                    entity.to_bits(),
                    err
                );
            }
        }
    }
}

#[derive(Resource)]
pub struct ItemDecayConfig {
    pub decay_seconds: f32,
    pub protected_items: Vec<u16>,
}

impl Default for ItemDecayConfig {
    fn default() -> Self {
        Self {
            decay_seconds: 300.0,
            protected_items: Vec::new(),
        }
    }
}

pub fn durability_check_system(items: Query<(&Durability, Option<&Equipped>)>) {
    for (durability, _equipped) in items.iter() {
        if durability.is_broken() {}
    }
}

pub fn item_durability_system(mut items: Query<(&mut Durability, Option<&Equipped>)>) {
    for (mut durability, equipped) in items.iter_mut() {
        if equipped.is_some() {
            durability.degrade_over_time(Duration::from_secs(1));
        }
    }
}

pub fn item_effect_system(mut items: Query<(&ItemData, &mut ItemEffect)>, time: Res<Time>) {
    for (item_data, mut effect) in items.iter_mut() {
        effect.update(time.delta(), item_data);
    }
}

#[derive(Bundle)]
pub struct BasicItemBundle {
    pub item_data: ItemData,
    pub weight: ItemWeight,
    pub durability: Durability,
}

#[derive(Bundle)]
pub struct WeaponBundle {
    pub item_data: ItemData,
    pub weight: ItemWeight,
    pub durability: Durability,
    pub weapon_stats: WeaponStats,
    pub equippable: Equippable,
}

#[derive(Bundle)]
pub struct ArmorBundle {
    pub item_data: ItemData,
    pub weight: ItemWeight,
    pub durability: Durability,
    pub armor_stats: ArmorStats,
    pub equippable: Equippable,
}

#[derive(Bundle)]
pub struct ConsumableBundle {
    pub item_data: ItemData,
    pub weight: ItemWeight,
    pub consumable: Consumable,
    pub stackable: Stackable,
}

pub struct ItemFactory;

impl ItemFactory {
    pub fn create_weapon(
        commands: &mut Commands,
        item_id: u16,
        name: &str,
        weapon_type: WeaponType,
        min_damage: u16,
        max_damage: u16,
    ) -> Entity {
        commands
            .spawn(WeaponBundle {
                item_data: ItemData {
                    item_id,
                    name: name.to_string(),
                    description: String::new(),
                    base_value: 100,
                    item_type: ItemType::Weapon,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                weight: ItemWeight(50),
                durability: Durability::new(100),
                weapon_stats: WeaponStats {
                    min_damage,
                    max_damage,
                    attack_speed: 1.0,
                    weapon_type,
                    range: 1,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                },
                equippable: Equippable {
                    slot: EquipSlot::MainHand,
                    stat_bonuses: StatBonuses::default(),
                },
            })
            .id()
    }

    pub fn create_armor(
        commands: &mut Commands,
        item_id: u16,
        name: &str,
        armor_type: ArmorType,
        slot: ArmorSlot,
        physical_resistance: u16,
    ) -> Entity {
        let equip_slot = match slot {
            ArmorSlot::Head => EquipSlot::Head,
            ArmorSlot::Chest => EquipSlot::Chest,
            ArmorSlot::Arms => EquipSlot::Arms,
            ArmorSlot::Hands => EquipSlot::Hands,
            ArmorSlot::Legs => EquipSlot::Legs,
            ArmorSlot::Feet => EquipSlot::Feet,
            ArmorSlot::Cloak => EquipSlot::Chest,
        };

        commands
            .spawn(ArmorBundle {
                item_data: ItemData {
                    item_id,
                    name: name.to_string(),
                    description: String::new(),
                    base_value: 100,
                    item_type: ItemType::Armor,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                weight: ItemWeight(80),
                durability: Durability::new(100),
                armor_stats: ArmorStats {
                    physical_resistance,
                    magical_resistance: 0,
                    armor_type,
                    slot,
                },
                equippable: Equippable {
                    slot: equip_slot,
                    stat_bonuses: StatBonuses::default(),
                },
            })
            .id()
    }

    pub fn create_consumable(
        commands: &mut Commands,
        item_id: u16,
        name: &str,
        effect: ConsumableEffect,
        effect_value: i32,
        stack_size: u16,
    ) -> Entity {
        commands
            .spawn(ConsumableBundle {
                item_data: ItemData {
                    item_id,
                    name: name.to_string(),
                    description: String::new(),
                    base_value: 10,
                    item_type: ItemType::Consumable,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                weight: ItemWeight(1),
                consumable: Consumable {
                    effect_type: effect,
                    effect_value,
                    duration_seconds: None,
                },
                stackable: Stackable {
                    stack_size,
                    max_stack: 100,
                },
            })
            .id()
    }

    pub fn create_gold(commands: &mut Commands, amount: u32) -> Entity {
        commands
            .spawn((
                ItemData {
                    item_id: 0x0EED,
                    name: "Gold".to_string(),
                    description: "Currency".to_string(),
                    base_value: 1,
                    item_type: ItemType::Currency,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                ItemWeight(0),
                Stackable {
                    stack_size: amount as u16,
                    max_stack: 60000,
                },
            ))
            .id()
    }
}

#[derive(Component, Debug, Clone)]
pub struct ItemEffect {
    pub effect_type: ItemEffectType,
    pub duration: Duration,
    pub remaining: Duration,
    pub intensity: f32,
    pub is_active: bool,
}

impl Default for ItemEffect {
    fn default() -> Self {
        Self {
            effect_type: ItemEffectType::Healing,
            duration: Duration::from_secs(0),
            remaining: Duration::from_secs(0),
            intensity: 0.0,
            is_active: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemEffectType {
    Healing,
    ManaRestore,
    StaminaRestore,
    BuffStrength,
    BuffDexterity,
    BuffIntelligence,
    BuffDefense,
    BuffDamage,
    Poison,
    Curse,
    Blessing,
}

impl ItemEffect {
    pub fn new(effect_type: ItemEffectType, duration: Duration, intensity: f32) -> Self {
        Self {
            effect_type,
            duration,
            remaining: duration,
            intensity,
            is_active: true,
        }
    }

    pub fn update(&mut self, delta: Duration, _item_data: &ItemData) {
        if !self.is_active {
            return;
        }

        self.remaining = self.remaining.saturating_sub(delta);

        if self.remaining.is_zero() {
            self.is_active = false;
        }
    }

    pub fn apply_effect(&self, target_stats: &mut CombatStats) -> bool {
        if !self.is_active {
            return false;
        }

        match self.effect_type {
            ItemEffectType::Healing => {
                let heal_amount = (self.intensity * 10.0) as u16;
                target_stats.heal(heal_amount);
                true
            }
            ItemEffectType::ManaRestore => {
                let restore_amount = (self.intensity * 5.0) as u16;
                target_stats.mana = (target_stats.mana + restore_amount).min(target_stats.max_mana);
                true
            }
            ItemEffectType::StaminaRestore => {
                let restore_amount = (self.intensity * 10.0) as u16;
                target_stats.stamina =
                    (target_stats.stamina + restore_amount).min(target_stats.max_stamina);
                true
            }
            ItemEffectType::BuffStrength => {
                let bonus = (self.intensity * 5.0) as i16;
                target_stats.strength = (target_stats.strength as i16 + bonus).max(0) as u16;
                true
            }
            ItemEffectType::BuffDexterity => {
                let bonus = (self.intensity * 5.0) as i16;
                target_stats.dexterity = (target_stats.dexterity as i16 + bonus).max(0) as u16;
                true
            }
            ItemEffectType::BuffIntelligence => {
                let bonus = (self.intensity * 5.0) as i16;
                target_stats.intelligence =
                    (target_stats.intelligence as i16 + bonus).max(0) as u16;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::housing_items::HouseLockdownComponent;
    use crate::core::ecs::systems::persistence_system::PersistenceConfig;
    use crate::core::gm_build::LockedBuilding;
    use crate::core::network_bridge::{EcsToNetEvent, SessionId, SessionLink};
    use crate::network::codec::UoPacket;
    use crate::persistence::entity_repository::EntityData;
    use crate::persistence::{EntityStore, PersistenceError, PersistenceResult};
    use glam::Vec3;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[derive(Debug, Default)]
    struct RecordingEntityStore {
        deleted_ids: Mutex<Vec<u64>>,
    }

    impl EntityStore for RecordingEntityStore {
        fn snapshot_entity(&self, _entity: Entity, _world: &World) -> Option<EntityData> {
            None
        }

        fn snapshot_entities(&self, _entities: &[Entity], _world: &World) -> Vec<EntityData> {
            Vec::new()
        }

        fn save_entity_data(&self, _entity_data: &EntityData) -> PersistenceResult<()> {
            Ok(())
        }

        fn save_entities_data(&self, _entities: &[EntityData]) -> PersistenceResult<()> {
            Ok(())
        }

        fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
            Err(PersistenceError::not_found("實體", &entity_id.to_string()))
        }

        fn save_entity(&self, _entity: Entity, _world: &World) -> PersistenceResult<()> {
            Ok(())
        }

        fn save_entities(&self, _entities: &[Entity], _world: &World) -> PersistenceResult<()> {
            Ok(())
        }

        fn load_entity(&self, entity_id: u64, _world: &mut World) -> PersistenceResult<Entity> {
            Err(PersistenceError::not_found("實體", &entity_id.to_string()))
        }

        fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
            if let Ok(mut ids) = self.deleted_ids.lock() {
                ids.push(entity_id);
            }
            Ok(())
        }

        fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
            Ok(Vec::new())
        }

        fn entity_exists(&self, _entity_id: u64) -> bool {
            false
        }
    }

    fn setup_decay_world(
        decay_seconds: f32,
        protected_items: Vec<u16>,
    ) -> (
        World,
        Arc<RecordingEntityStore>,
        mpsc::Receiver<EcsToNetEvent>,
    ) {
        let mut world = World::new();
        let store = Arc::new(RecordingEntityStore::default());
        let ps = PersistenceSystem::new(Some(store.clone()), None, PersistenceConfig::default());
        let (_in_tx, in_rx) = mpsc::channel(8);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (out_tx, out_rx) = mpsc::channel(16);
        let sid = SessionId(7);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
        bridge.register_session(sid, addr, out_tx);
        let _player = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();

        world.insert_resource(ps);
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());
        world.insert_resource(ItemDecayConfig {
            decay_seconds,
            protected_items,
        });
        (world, store, out_rx)
    }

    fn run_decay_once(world: &mut World) {
        let mut schedule = Schedule::default();
        schedule.add_systems(item_decay_system);
        schedule.run(world);
    }

    #[test]
    fn expired_ground_item_despawns_broadcasts_0x1d_and_deletes_sqlite() {
        let (mut world, store, mut out_rx) = setup_decay_world(10.0, Vec::new());
        let expired_at = Instant::now() - Duration::from_secs(30);
        let entity = world
            .spawn((
                Item::new(0x0EED, "Gold Coin"),
                Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
                OnGround {
                    position: (102.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();
        let serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(entity);

        run_decay_once(&mut world);

        assert!(world.get_entity(entity).is_err(), "過期地上物品應被 despawn");
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(serial)
                .is_none(),
            "過期地上物品應解除 Serial 映射"
        );
        let mut received_delete = false;
        while let Ok(ev) = out_rx.try_recv() {
            if matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial: s }) if s == serial
            ) {
                received_delete = true;
            }
        }
        assert!(received_delete, "應向 AOI 內玩家廣播 0x1D DeleteObject");

        // 等待背景執行緒消化刪除指令
        std::thread::sleep(Duration::from_millis(50));
        let deleted = store.deleted_ids.lock().expect("lock").clone();
        assert_eq!(deleted, vec![entity.to_bits()]);
    }

    #[test]
    fn exempts_immovable_protected_lockdown_and_locked_building() {
        let (mut world, _store, _out_rx) = setup_decay_world(10.0, vec![0x1234]);
        let expired_at = Instant::now() - Duration::from_secs(30);

        let mut immovable_item = Item::new(0x0EED, "Static Deco");
        immovable_item.movable = false;
        let immovable = world
            .spawn((
                immovable_item,
                OnGround {
                    position: (100.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();

        let protected = world
            .spawn((
                Item::new(0x1234, "Protected Relic"),
                OnGround {
                    position: (100.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();

        let lockdown = world
            .spawn((
                Item::new(0x0EED, "Lockdown Gold"),
                HouseLockdownComponent {
                    house_id: 1,
                    locked_by: 1,
                    original_movable: true,
                },
                OnGround {
                    position: (100.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();

        let locked = world
            .spawn((
                Item::new(0x0EED, "GM Locked"),
                LockedBuilding {
                    region: String::new(),
                    source: "lock".to_string(),
                    locked_at_ms: 0,
                },
                OnGround {
                    position: (100.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();

        run_decay_once(&mut world);

        assert!(world.get_entity(immovable).is_ok(), "movable=false 應豁免");
        assert!(world.get_entity(protected).is_ok(), "protected_items 應豁免");
        assert!(world.get_entity(lockdown).is_ok(), "HouseLockdown 應豁免");
        assert!(world.get_entity(locked).is_ok(), "LockedBuilding 應豁免");
    }

    #[test]
    fn zero_decay_seconds_disables_automatic_decay() {
        let (mut world, _store, _out_rx) = setup_decay_world(0.0, Vec::new());
        let expired_at = Instant::now() - Duration::from_secs(3600);
        let entity = world
            .spawn((
                Item::new(0x0EED, "Gold"),
                OnGround {
                    position: (100.0, 100.0),
                    map_id: 0,
                    dropped_at: expired_at,
                },
            ))
            .id();

        run_decay_once(&mut world);
        assert!(
            world.get_entity(entity).is_ok(),
            "decay_seconds=0 應停用自動回收"
        );
    }
}
