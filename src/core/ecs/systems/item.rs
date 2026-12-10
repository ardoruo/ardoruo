use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};

use super::inventory::{EquipSlot, ItemWeight, Stackable};
use crate::core::ecs::systems::combat::CombatStats;
use bevy_time::Time;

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
    Teleport,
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

pub fn item_decay_system(
    mut commands: Commands,
    items: Query<(
        Entity,
        &OnGround,
        Option<&crate::core::ecs::systems::housing_items::HouseLockdownComponent>,
        Option<&crate::core::gm_build::LockedBuilding>,
    )>,
    decay_config: Option<Res<ItemDecayConfig>>,
) {
    let decay_time = decay_config.map(|c| c.decay_seconds).unwrap_or(300.0);

    for (entity, on_ground, lockdown, locked) in items.iter() {
        // `T-04-04`：房屋 Lockdown 物品豁免自然腐化。
        if lockdown.is_some() {
            continue;
        }
        // `GM-17`：`[lock`／`[freeze` 永久鎖定建築組件不參與 Decay。
        if locked.is_some() {
            continue;
        }
        if on_ground.dropped_at.elapsed().as_secs_f32() > decay_time {
            commands.entity(entity).despawn();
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
