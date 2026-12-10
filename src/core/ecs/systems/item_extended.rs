use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use super::combat::CombatStats;
use super::item::{ArmorStats, ItemData, ItemRarity, ItemType, WeaponStats};
use crate::core::ecs::events::DamageType;

#[derive(Component, Debug, Clone)]
pub struct ExtendedItemData {
    pub base: ItemData,
    pub durability: u16,
    pub max_durability: u16,
    pub enchantments: Vec<ItemEnchantment>,
    pub sockets: Vec<ItemSocket>,
    pub set_bonus: Option<ItemSetBonus>,
    pub bound_to: Option<Entity>,
    pub soulbound: bool,
    pub tradeable: bool,
    pub droppable: bool,
    pub sellable: bool,
    pub created_at: Instant,
    pub last_used: Option<Instant>,
    pub use_count: u32,
    pub custom_properties: HashMap<String, String>,
}

impl ExtendedItemData {
    pub fn new(base: ItemData) -> Self {
        Self {
            base,
            durability: 100,
            max_durability: 100,
            enchantments: Vec::new(),
            sockets: Vec::new(),
            set_bonus: None,
            bound_to: None,
            soulbound: false,
            tradeable: true,
            droppable: true,
            sellable: true,
            created_at: Instant::now(),
            last_used: None,
            use_count: 0,
            custom_properties: HashMap::new(),
        }
    }

    pub fn take_damage(&mut self, amount: u16) -> bool {
        if self.durability <= amount {
            self.durability = 0;
            info!("💥 物品 {} 已損壞", self.base.name);
            false
        } else {
            self.durability -= amount;
            true
        }
    }

    pub fn repair(&mut self, amount: u16) -> bool {
        if self.durability >= self.max_durability {
            return false;
        }

        self.durability = (self.durability + amount).min(self.max_durability);
        true
    }

    pub fn add_enchantment(&mut self, enchantment: ItemEnchantment) -> bool {
        if self.enchantments.len() >= 3 {
            warn!("❌ 物品已達到最大附魔數量");
            return false;
        }

        self.enchantments.push(enchantment);
        true
    }

    pub fn remove_enchantment(&mut self, index: usize) -> bool {
        if index < self.enchantments.len() {
            self.enchantments.remove(index);
            true
        } else {
            false
        }
    }

    pub fn add_socket(&mut self, socket: ItemSocket) -> bool {
        if self.sockets.len() >= 2 {
            warn!("❌ 物品已達到最大插槽數量");
            return false;
        }

        self.sockets.push(socket);
        true
    }

    pub fn remove_socket(&mut self, index: usize) -> bool {
        if index < self.sockets.len() {
            self.sockets.remove(index);
            true
        } else {
            false
        }
    }

    pub fn bind_to(&mut self, entity: Entity) {
        self.bound_to = Some(entity);
        self.soulbound = true;
        self.tradeable = false;
        self.droppable = false;
    }

    pub fn unbind(&mut self) {
        self.bound_to = None;
        self.soulbound = false;
        self.tradeable = true;
        self.droppable = true;
    }

    pub fn can_use(&self, user: Entity) -> bool {
        if self.soulbound {
            if let Some(bound_to) = self.bound_to {
                return bound_to == user;
            }
        }
        true
    }

    pub fn use_item(&mut self) {
        self.last_used = Some(Instant::now());
        self.use_count += 1;
    }

    pub fn get_total_bonus(&self, bonus_type: ItemBonusType) -> f32 {
        let mut total = 0.0;

        for enchantment in &self.enchantments {
            if enchantment.bonus_type == bonus_type {
                total += enchantment.bonus_value;
            }
        }

        for socket in &self.sockets {
            if let Some(gem) = &socket.gem {
                if gem.bonus_type == bonus_type {
                    total += gem.bonus_value;
                }
            }
        }

        if let Some(set_bonus) = &self.set_bonus {
            for bonus in &set_bonus.bonuses {
                if bonus.bonus_type == bonus_type {
                    total += bonus.bonus_value;
                }
            }
        }

        total
    }

    pub fn get_rarity_multiplier(&self) -> f32 {
        match self.base.rarity {
            ItemRarity::Common => 1.0,
            ItemRarity::Uncommon => 1.2,
            ItemRarity::Rare => 1.5,
            ItemRarity::Epic => 2.0,
            ItemRarity::Legendary => 3.0,
            ItemRarity::Artifact => 5.0,
        }
    }

    pub fn calculate_value(&self) -> u32 {
        let base_value = self.base.base_value as f32;
        let rarity_multiplier = self.get_rarity_multiplier();
        let enchantment_bonus = self.enchantments.len() as f32 * 0.5;
        let socket_bonus = self.sockets.len() as f32 * 0.3;
        let durability_factor = self.durability as f32 / self.max_durability as f32;

        (base_value
            * rarity_multiplier
            * (1.0 + enchantment_bonus + socket_bonus)
            * durability_factor) as u32
    }
}

#[derive(Debug, Clone)]
pub struct ItemEnchantment {
    pub name: String,
    pub bonus_type: ItemBonusType,
    pub bonus_value: f32,
    pub duration: Option<Duration>,
    pub charges: Option<u16>,
    pub level: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemBonusType {
    Strength,
    Dexterity,
    Intelligence,
    Health,
    Mana,
    Stamina,
    Damage,
    Defense,
    Speed,
    CriticalChance,
    CriticalDamage,
    Dodge,
    Block,
    Parry,
    Healing,
    ManaRegen,
    StaminaRegen,
    HealthRegen,
    Experience,
    Gold,
    Luck,
}

#[derive(Debug, Clone)]
pub struct ItemSocket {
    pub socket_type: SocketType,
    pub gem: Option<ItemGem>,
    pub empty: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketType {
    Red,
    Blue,
    Green,
    Yellow,
    Purple,
    Prismatic,
}

#[derive(Debug, Clone)]
pub struct ItemGem {
    pub name: String,
    pub bonus_type: ItemBonusType,
    pub bonus_value: f32,
    pub quality: GemQuality,
    pub level: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GemQuality {
    Chipped,
    Flawed,
    Normal,
    Flawless,
    Perfect,
}

#[derive(Debug, Clone)]
pub struct ItemSetBonus {
    pub set_name: String,
    pub pieces_required: u8,
    pub bonuses: Vec<ItemEnchantment>,
}

#[derive(Component, Debug, Clone)]
pub struct ExtendedWeaponStats {
    pub base: WeaponStats,
    pub damage_type: DamageType,
    pub critical_chance: f32,
    pub critical_multiplier: f32,
    pub armor_penetration: f32,
    pub life_steal: f32,
    pub mana_steal: f32,
    proc_effects: Vec<ProcEffect>,
    skill_bonuses: HashMap<u16, f32>,
}

impl ExtendedWeaponStats {
    pub fn new(base: WeaponStats, damage_type: DamageType) -> Self {
        Self {
            base,
            damage_type,
            critical_chance: 0.05,
            critical_multiplier: 2.0,
            armor_penetration: 0.0,
            life_steal: 0.0,
            mana_steal: 0.0,
            proc_effects: Vec::new(),
            skill_bonuses: HashMap::new(),
        }
    }

    pub fn calculate_damage(&self, attacker_stats: &CombatStats) -> u16 {
        let base_damage = self.base.min_damage
            + rand::random::<u16>() % (self.base.max_damage - self.base.min_damage + 1);

        let strength_bonus = attacker_stats.strength as f32 * 0.1;
        let dexterity_bonus = attacker_stats.dexterity as f32 * 0.05;

        let mut damage = (base_damage as f32 * (1.0 + strength_bonus + dexterity_bonus)) as u16;

        if rand::random::<f32>() < self.critical_chance {
            damage = (damage as f32 * self.critical_multiplier) as u16;
        }

        damage
    }

    pub fn add_proc_effect(&mut self, effect: ProcEffect) {
        self.proc_effects.push(effect);
    }

    pub fn add_skill_bonus(&mut self, skill_id: u16, bonus: f32) {
        self.skill_bonuses.insert(skill_id, bonus);
    }

    pub fn get_skill_bonus(&self, skill_id: u16) -> f32 {
        self.skill_bonuses.get(&skill_id).copied().unwrap_or(0.0)
    }

    pub fn check_procs(&self) -> Vec<&ProcEffect> {
        self.proc_effects
            .iter()
            .filter(|effect| rand::random::<f32>() < effect.chance)
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct ProcEffect {
    pub name: String,
    pub effect_type: ProcType,
    pub chance: f32,
    pub damage: Option<u16>,
    pub heal: Option<u16>,
    pub duration: Option<Duration>,
    pub cooldown: Duration,
    pub last_proc: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcType {
    OnHit,
    OnCrit,
    OnKill,
    OnDamageTaken,
    OnHeal,
}

#[derive(Component, Debug, Clone)]
pub struct ExtendedArmorStats {
    pub base: ArmorStats,
    pub elemental_resistances: HashMap<DamageType, u16>,
    pub set_bonus: Option<ArmorSetBonus>,
    pub weight_class: ArmorWeight,
    mobility_penalty: f32,
    stamina_cost: f32,
}

impl ExtendedArmorStats {
    pub fn new(base: ArmorStats) -> Self {
        let mut elemental_resistances = HashMap::new();
        elemental_resistances.insert(DamageType::Fire, 0);
        elemental_resistances.insert(DamageType::Cold, 0);
        elemental_resistances.insert(DamageType::Poison, 0);
        elemental_resistances.insert(DamageType::Energy, 0);
        elemental_resistances.insert(DamageType::Magical, 0);

        Self {
            base,
            elemental_resistances,
            set_bonus: None,
            weight_class: ArmorWeight::Medium,
            mobility_penalty: 0.0,
            stamina_cost: 0.0,
        }
    }

    pub fn get_total_resistance(&self, damage_type: DamageType) -> u16 {
        let base_resistance = match damage_type {
            DamageType::Physical => self.base.physical_resistance,
            DamageType::Magical => self.base.magical_resistance,
            _ => *self.elemental_resistances.get(&damage_type).unwrap_or(&0),
        };

        if let Some(set_bonus) = &self.set_bonus {
            base_resistance + set_bonus.resistance_bonus
        } else {
            base_resistance
        }
    }

    pub fn set_weight_class(&mut self, weight_class: ArmorWeight) {
        self.weight_class = weight_class;

        match weight_class {
            ArmorWeight::Light => {
                self.mobility_penalty = 0.0;
                self.stamina_cost = 0.0;
            }
            ArmorWeight::Medium => {
                self.mobility_penalty = 0.1;
                self.stamina_cost = 0.05;
            }
            ArmorWeight::Heavy => {
                self.mobility_penalty = 0.2;
                self.stamina_cost = 0.1;
            }
        }
    }

    pub fn get_mobility_penalty(&self) -> f32 {
        self.mobility_penalty
    }

    pub fn get_stamina_cost(&self) -> f32 {
        self.stamina_cost
    }

    pub fn add_elemental_resistance(&mut self, damage_type: DamageType, amount: u16) {
        *self.elemental_resistances.entry(damage_type).or_insert(0) += amount;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmorWeight {
    Light,
    Medium,
    Heavy,
}

#[derive(Debug, Clone)]
pub struct ArmorSetBonus {
    pub set_name: String,
    pub pieces_required: u8,
    pub resistance_bonus: u16,
    pub stat_bonuses: HashMap<ItemBonusType, f32>,
}

#[derive(Component, Debug, Clone)]
pub struct ConsumableStats {
    pub effect_type: ConsumableEffect,
    pub potency: u16,
    pub duration: Duration,
    pub cooldown: Duration,
    pub stack_size: u16,
    pub charges: u16,
    pub last_used: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumableEffect {
    Heal,
    ManaRestore,
    StaminaRestore,
    Buff,
    Debuff,
    Cure,
    Resurrection,
    Teleport,
    Summon,
}

impl ConsumableStats {
    pub fn can_use(&self) -> bool {
        if let Some(last_used) = self.last_used {
            last_used.elapsed() >= self.cooldown
        } else {
            true
        }
    }

    pub fn use_item(&mut self) -> bool {
        if self.can_use() && self.charges > 0 {
            self.last_used = Some(Instant::now());
            self.charges -= 1;
            true
        } else {
            false
        }
    }

    pub fn refill(&mut self, amount: u16) {
        self.charges = self.charges.saturating_add(amount);
    }
}

#[derive(Component, Debug, Clone)]
pub struct CraftingMaterial {
    pub material_type: MaterialType,
    pub quality: MaterialQuality,
    pub required_skill: u16,
    pub required_skill_level: u8,
    pub base_yield: u16,
    pub bonus_yield: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialType {
    Ore,
    Wood,
    Leather,
    Cloth,
    Herb,
    Gem,
    Essence,
    Component,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialQuality {
    Poor,
    Common,
    Good,
    Excellent,
    Perfect,
}

pub struct ItemFactory;

impl ItemFactory {
    pub fn create_weapon(
        name: &str,
        weapon_type: super::item::WeaponType,
        min_damage: u16,
        max_damage: u16,
        rarity: ItemRarity,
    ) -> (ExtendedItemData, ExtendedWeaponStats) {
        let item_data = ItemData {
            item_id: 0,
            name: name.to_string(),
            description: format!("一把強大的{}", name),
            base_value: 100,
            item_type: ItemType::Weapon,
            rarity,
            level_requirement: 1,
        };

        let extended_data = ExtendedItemData::new(item_data);

        let weapon_stats = WeaponStats {
            min_damage,
            max_damage,
            attack_speed: 1.0,
            weapon_type,
            range: 1,
        };

        let extended_weapon = ExtendedWeaponStats::new(weapon_stats, DamageType::Physical);

        (extended_data, extended_weapon)
    }

    pub fn create_armor(
        name: &str,
        armor_type: super::item::ArmorType,
        physical_resistance: u16,
        magical_resistance: u16,
        rarity: ItemRarity,
    ) -> (ExtendedItemData, ExtendedArmorStats) {
        let item_data = ItemData {
            item_id: 0,
            name: name.to_string(),
            description: format!("一件堅固的{}", name),
            base_value: 50,
            item_type: ItemType::Armor,
            rarity,
            level_requirement: 1,
        };

        let extended_data = ExtendedItemData::new(item_data);

        let armor_stats = ArmorStats {
            physical_resistance,
            magical_resistance,
            armor_type,
            slot: super::item::ArmorSlot::Chest,
        };

        let extended_armor = ExtendedArmorStats::new(armor_stats);

        (extended_data, extended_armor)
    }

    pub fn create_consumable(
        name: &str,
        effect_type: ConsumableEffect,
        potency: u16,
        rarity: ItemRarity,
    ) -> (ExtendedItemData, ConsumableStats) {
        let item_data = ItemData {
            item_id: 0,
            name: name.to_string(),
            description: format!("一個有用的{}", name),
            base_value: 10,
            item_type: ItemType::Consumable,
            rarity,
            level_requirement: 1,
        };

        let extended_data = ExtendedItemData::new(item_data);

        let consumable_stats = ConsumableStats {
            effect_type,
            potency,
            duration: Duration::from_secs(30),
            cooldown: Duration::from_secs(5),
            stack_size: 10,
            charges: 1,
            last_used: None,
        };

        (extended_data, consumable_stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::item::{ArmorSlot, ArmorType, WeaponType};

    #[test]
    fn test_extended_item_data() {
        let base_data = ItemData {
            item_id: 1,
            name: "測試物品".to_string(),
            description: "測試用物品".to_string(),
            base_value: 100,
            item_type: ItemType::Weapon,
            rarity: ItemRarity::Common,
            level_requirement: 1,
        };

        let mut item = ExtendedItemData::new(base_data);

        assert_eq!(item.base.name, "測試物品");
        assert_eq!(item.durability, 100);
        assert_eq!(item.max_durability, 100);
        assert!(item.tradeable);
        assert!(item.droppable);
        assert!(item.sellable);

        let damaged = item.take_damage(30);
        assert!(damaged);
        assert_eq!(item.durability, 70);

        let repaired = item.repair(20);
        assert!(repaired);
        assert_eq!(item.durability, 90);

        let enchantment = ItemEnchantment {
            name: "力量附魔".to_string(),
            bonus_type: ItemBonusType::Strength,
            bonus_value: 5.0,
            duration: None,
            charges: None,
            level: 1,
        };

        let added = item.add_enchantment(enchantment);
        assert!(added);
        assert_eq!(item.enchantments.len(), 1);

        let bonus = item.get_total_bonus(ItemBonusType::Strength);
        assert_eq!(bonus, 5.0);

        let value = item.calculate_value();
        assert!(value > 0);
    }

    #[test]
    fn test_extended_weapon_stats() {
        let base_stats = WeaponStats {
            min_damage: 10,
            max_damage: 20,
            attack_speed: 1.0,
            weapon_type: WeaponType::Sword,
            range: 1,
        };

        let mut weapon = ExtendedWeaponStats::new(base_stats.clone(), DamageType::Physical);
        weapon.critical_chance = 0.0;

        let attacker_stats = CombatStats {
            strength: 0,
            dexterity: 0,
            ..Default::default()
        };
        let damage = weapon.calculate_damage(&attacker_stats);

        assert!((10..=20).contains(&damage), "damage={damage}");

        let proc_effect = ProcEffect {
            name: "火焰打擊".to_string(),
            effect_type: ProcType::OnHit,
            chance: 0.1,
            damage: Some(10),
            heal: None,
            duration: None,
            cooldown: Duration::from_secs(5),
            last_proc: None,
        };

        let mut weapon_with_proc = ExtendedWeaponStats::new(base_stats, DamageType::Physical);
        weapon_with_proc.add_proc_effect(proc_effect);

        let procs = weapon_with_proc.check_procs();
        assert!(procs.len() <= 1);
    }

    #[test]
    fn test_extended_armor_stats() {
        let base_stats = ArmorStats {
            physical_resistance: 10,
            magical_resistance: 5,
            armor_type: ArmorType::Plate,
            slot: ArmorSlot::Chest,
        };

        let mut armor = ExtendedArmorStats::new(base_stats);

        let physical_resistance = armor.get_total_resistance(DamageType::Physical);
        assert_eq!(physical_resistance, 10);

        let fire_resistance = armor.get_total_resistance(DamageType::Fire);
        assert_eq!(fire_resistance, 0);

        armor.add_elemental_resistance(DamageType::Fire, 5);
        let new_fire_resistance = armor.get_total_resistance(DamageType::Fire);
        assert_eq!(new_fire_resistance, 5);

        armor.set_weight_class(ArmorWeight::Heavy);
        assert_eq!(armor.get_mobility_penalty(), 0.2);
        assert_eq!(armor.get_stamina_cost(), 0.1);
    }

    #[test]
    fn test_consumable_stats() {
        let mut consumable = ConsumableStats {
            effect_type: ConsumableEffect::Heal,
            potency: 50,
            duration: Duration::from_secs(0),
            cooldown: Duration::from_secs(5),
            stack_size: 10,
            charges: 3,
            last_used: None,
        };

        assert!(consumable.can_use());

        let used = consumable.use_item();
        assert!(used);
        assert_eq!(consumable.charges, 2);
        assert!(!consumable.can_use());

        consumable.refill(2);
        assert_eq!(consumable.charges, 4);
    }

    #[test]
    fn test_item_factory() {
        let (weapon_data, weapon_stats) =
            ItemFactory::create_weapon("鋼鐵長劍", WeaponType::Sword, 15, 25, ItemRarity::Uncommon);

        assert_eq!(weapon_data.base.name, "鋼鐵長劍");
        assert_eq!(weapon_data.base.item_type, ItemType::Weapon);
        assert_eq!(weapon_stats.base.min_damage, 15);
        assert_eq!(weapon_stats.base.max_damage, 25);

        let (armor_data, armor_stats) =
            ItemFactory::create_armor("鋼鐵胸甲", ArmorType::Plate, 20, 10, ItemRarity::Rare);

        assert_eq!(armor_data.base.name, "鋼鐵胸甲");
        assert_eq!(armor_data.base.item_type, ItemType::Armor);
        assert_eq!(armor_stats.base.physical_resistance, 20);
        assert_eq!(armor_stats.base.magical_resistance, 10);

        let (consumable_data, consumable_stats) = ItemFactory::create_consumable(
            "治療藥水",
            ConsumableEffect::Heal,
            100,
            ItemRarity::Common,
        );

        assert_eq!(consumable_data.base.name, "治療藥水");
        assert_eq!(consumable_data.base.item_type, ItemType::Consumable);
        assert_eq!(consumable_stats.effect_type, ConsumableEffect::Heal);
        assert_eq!(consumable_stats.potency, 100);
    }
}
