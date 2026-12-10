use bevy_ecs::prelude::*;
use std::collections::HashMap;

#[derive(Component, Debug, Clone)]
pub struct Inventory {
    pub items: Vec<Entity>,
    pub max_slots: u16,
    pub max_weight: u16,
    pub current_weight: u16,
    pub gold: u32,
}

impl Default for Inventory {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            max_slots: 125,
            max_weight: 400,
            current_weight: 0,
            gold: 0,
        }
    }
}

impl Inventory {
    pub fn new(max_slots: u16, max_weight: u16) -> Self {
        Self {
            items: Vec::new(),
            max_slots,
            max_weight,
            current_weight: 0,
            gold: 0,
        }
    }

    pub fn available_slots(&self) -> u16 {
        self.max_slots.saturating_sub(self.items.len() as u16)
    }

    pub fn available_weight(&self) -> u16 {
        self.max_weight.saturating_sub(self.current_weight)
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= self.max_slots as usize
    }

    pub fn can_add_item(&self, weight: u16) -> bool {
        !self.is_full()
            && self
                .current_weight
                .checked_add(weight)
                .is_some_and(|total| total <= self.max_weight)
    }

    pub fn add_item(&mut self, item: Entity, weight: u16) -> bool {
        if !self.can_add_item(weight) {
            return false;
        }
        self.items.push(item);
        self.current_weight += weight;
        true
    }

    pub fn remove_item(&mut self, item: Entity, weight: u16) -> bool {
        if let Some(pos) = self.items.iter().position(|&i| i == item) {
            self.items.remove(pos);
            self.current_weight = self.current_weight.saturating_sub(weight);
            return true;
        }
        false
    }

    pub fn contains(&self, item: Entity) -> bool {
        self.items.contains(&item)
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn add_gold(&mut self, amount: u32) {
        self.gold = self.gold.saturating_add(amount);
    }

    pub fn remove_gold(&mut self, amount: u32) -> bool {
        if self.gold >= amount {
            self.gold -= amount;
            return true;
        }
        false
    }
}

#[derive(Component, Debug, Clone, Default)]
pub struct Equipment {
    pub slots: HashMap<EquipSlot, Entity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EquipSlot {
    Head,
    Neck,
    Chest,
    Arms,
    Hands,
    Legs,
    Feet,
    MainHand,
    OffHand,
    Ring1,
    Ring2,
    Talisman,
}

impl Equipment {
    pub fn equip(&mut self, slot: EquipSlot, item: Entity) -> Option<Entity> {
        self.slots.insert(slot, item)
    }

    pub fn unequip(&mut self, slot: EquipSlot) -> Option<Entity> {
        self.slots.remove(&slot)
    }

    pub fn get_equipped(&self, slot: EquipSlot) -> Option<Entity> {
        self.slots.get(&slot).copied()
    }

    pub fn is_slot_empty(&self, slot: EquipSlot) -> bool {
        !self.slots.contains_key(&slot)
    }

    pub fn equipped_items(&self) -> impl Iterator<Item = (&EquipSlot, &Entity)> {
        self.slots.iter()
    }
}

#[derive(Component, Debug, Clone)]
pub struct ItemWeight(pub u16);

#[derive(Component, Debug, Clone)]
pub struct Stackable {
    pub stack_size: u16,
    pub max_stack: u16,
}

impl Default for Stackable {
    fn default() -> Self {
        Self {
            stack_size: 1,
            max_stack: 60000,
        }
    }
}

impl Stackable {
    pub fn can_stack(&self, amount: u16) -> bool {
        self.stack_size + amount <= self.max_stack
    }

    pub fn add(&mut self, amount: u16) -> u16 {
        let can_add = self.max_stack.saturating_sub(self.stack_size);
        let actual_add = amount.min(can_add);
        self.stack_size += actual_add;
        amount - actual_add
    }

    pub fn remove(&mut self, amount: u16) -> bool {
        if self.stack_size >= amount {
            self.stack_size -= amount;
            return true;
        }
        false
    }
}

#[derive(Component, Debug, Clone)]
pub struct Container {
    pub items: Vec<Entity>,
    pub max_items: u16,
    pub max_weight: u16,
    pub current_weight: u16,
    pub is_locked: bool,
}

impl Default for Container {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            max_items: 125,
            max_weight: 400,
            current_weight: 0,
            is_locked: false,
        }
    }
}

impl Container {
    pub fn can_add(&self, weight: u16) -> bool {
        !self.is_locked
            && self.items.len() < self.max_items as usize
            && self
                .current_weight
                .checked_add(weight)
                .is_some_and(|total| total <= self.max_weight)
    }

    pub fn add_item(&mut self, item: Entity, weight: u16) -> bool {
        if !self.can_add(weight) {
            return false;
        }
        self.items.push(item);
        self.current_weight += weight;
        true
    }

    pub fn remove_item(&mut self, item: Entity, weight: u16) -> bool {
        if let Some(pos) = self.items.iter().position(|&i| i == item) {
            self.items.remove(pos);
            self.current_weight = self.current_weight.saturating_sub(weight);
            return true;
        }
        false
    }
}

pub fn inventory_weight_update_system(
    mut inventories: Query<&mut Inventory>,
    items: Query<&ItemWeight>,
) {
    for mut inventory in inventories.iter_mut() {
        let mut total_weight: u16 = 0;
        for &item_entity in &inventory.items {
            if let Ok(weight) = items.get(item_entity) {
                total_weight = total_weight.saturating_add(weight.0);
            }
        }
        inventory.current_weight = total_weight;
    }
}

pub fn container_weight_update_system(
    mut containers: Query<&mut Container>,
    items: Query<&ItemWeight>,
) {
    for mut container in containers.iter_mut() {
        let mut total_weight: u16 = 0;
        for &item_entity in &container.items {
            if let Ok(weight) = items.get(item_entity) {
                total_weight = total_weight.saturating_add(weight.0);
            }
        }
        container.current_weight = total_weight;
    }
}

#[derive(Resource, Default)]
pub struct InventoryConfig {
    pub default_max_slots: u16,
    pub default_max_weight: u16,
    pub gold_weight: u16,
}

impl InventoryConfig {
    pub fn new() -> Self {
        Self {
            default_max_slots: 125,
            default_max_weight: 400,
            gold_weight: 0,
        }
    }
}
