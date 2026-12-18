use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

use super::combat::CombatStats;
use super::item::{
    ArmorStats, Consumable, ConsumableEffect as ItemConsumableEffect, ItemData, ItemRarity,
    ItemType, WeaponStats, consumable_spec_by_item_id,
};
use super::world_objects::send_sys_message;
use crate::core::ecs::components::{Item, Mobile};
use crate::core::ecs::events::{DamageType, ItemUsedEvent};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::consume_backpack_item_entity;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::network::codec::UoPacket;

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
            damage_bonus: 0,
            hit_chance_bonus: 0,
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

#[derive(Resource, Default)]
struct ConsumableUseEventCursor(bevy_ecs::message::MessageCursor<ItemUsedEvent>);

#[derive(Debug, Clone, Copy)]
struct ResolvedConsumable {
    effect: ItemConsumableEffect,
    potency: u16,
    message: &'static str,
    exhausted: bool,
}

fn map_extended_effect(effect: ConsumableEffect) -> (ItemConsumableEffect, &'static str) {
    match effect {
        ConsumableEffect::Heal => (ItemConsumableEffect::HealHealth, "你喝下治療藥水。"),
        ConsumableEffect::ManaRestore => (ItemConsumableEffect::HealMana, "你喝下法力藥水。"),
        ConsumableEffect::StaminaRestore => {
            (ItemConsumableEffect::HealStamina, "你喝下活力藥水。")
        }
        ConsumableEffect::Cure => (ItemConsumableEffect::Cure, "你喝下解毒藥水。"),
        ConsumableEffect::Buff
        | ConsumableEffect::Debuff
        | ConsumableEffect::Resurrection
        | ConsumableEffect::Teleport
        | ConsumableEffect::Summon => (ItemConsumableEffect::BuffStrength, "你使用了消耗品。"),
    }
}

fn resolve_consumable_use(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    event_item_id: u32,
) -> Option<ResolvedConsumable> {
    let item_id = world
        .get::<Item>(item_entity)
        .map(|i| i.item_id)
        .or_else(|| world.get::<ItemData>(item_entity).map(|d| d.item_id))
        .or_else(|| u16::try_from(event_item_id).ok());
    let spec_msg = item_id.and_then(consumable_spec_by_item_id).map(|s| s.message);

    if let Some(mut stats) = world.get_mut::<ConsumableStats>(item_entity) {
        if !stats.can_use() {
            if let Some(session_id) = world.get::<SessionLink>(player).map(|s| s.session_id) {
                send_sys_message(world, session_id, "物品尚未冷卻完成。");
            }
            return None;
        }
        if !stats.use_item() {
            return None;
        }
        let (effect, default_msg) = map_extended_effect(stats.effect_type);
        return Some(ResolvedConsumable {
            effect,
            potency: stats.potency,
            message: spec_msg.unwrap_or(default_msg),
            exhausted: stats.charges == 0,
        });
    }

    if let Some(consumable) = world.get::<Consumable>(item_entity).cloned() {
        let potency = u16::try_from(consumable.effect_value.max(0)).unwrap_or(u16::MAX);
        return Some(ResolvedConsumable {
            effect: consumable.effect_type,
            potency,
            message: spec_msg.unwrap_or("你使用了消耗品。"),
            exhausted: true,
        });
    }

    let spec = item_id.and_then(consumable_spec_by_item_id)?;
    Some(ResolvedConsumable {
        effect: spec.effect_type,
        potency: spec.potency,
        message: spec.message,
        exhausted: true,
    })
}

fn send_stat_update(world: &mut World, player: Entity, make_packet: impl FnOnce(u32) -> UoPacket) {
    let Some(session_id) = world.get::<SessionLink>(player).map(|l| l.session_id) else {
        return;
    };
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(player))
    else {
        return;
    };
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(make_packet(serial)));
    }
}

fn apply_consumable_effect(
    world: &mut World,
    player: Entity,
    effect: ItemConsumableEffect,
    potency: u16,
) {
    match effect {
        ItemConsumableEffect::HealHealth => {
            let updated = world.get_mut::<CombatStats>(player).map(|mut stats| {
                stats.heal(potency);
                (stats.hit_points, stats.max_hit_points)
            });
            if let Some((hp, max_hp)) = updated {
                send_stat_update(world, player, |serial| UoPacket::UpdateHealth {
                    serial,
                    max_hp,
                    hp,
                });
            }
        }
        ItemConsumableEffect::HealMana => {
            let updated = world.get_mut::<CombatStats>(player).map(|mut stats| {
                stats.mana = stats.mana.saturating_add(potency).min(stats.max_mana);
                (stats.mana, stats.max_mana)
            });
            if let Some((mana, max_mana)) = updated {
                send_stat_update(world, player, |serial| UoPacket::UpdateMana {
                    serial,
                    max_mana,
                    mana,
                });
            }
        }
        ItemConsumableEffect::HealStamina => {
            let updated = world.get_mut::<CombatStats>(player).map(|mut stats| {
                stats.stamina = stats.stamina.saturating_add(potency).min(stats.max_stamina);
                (stats.stamina, stats.max_stamina)
            });
            if let Some((stamina, max_stamina)) = updated {
                send_stat_update(world, player, |serial| UoPacket::UpdateStamina {
                    serial,
                    max_stamina,
                    stamina,
                });
            }
        }
        ItemConsumableEffect::Cure => {
            if let Some(mut mobile) = world.get_mut::<Mobile>(player) {
                mobile.clear_poison();
            }
        }
        ItemConsumableEffect::Poison => {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if let Some(mut mobile) = world.get_mut::<Mobile>(player) {
                mobile.poison(3, now_ms);
            }
        }
        ItemConsumableEffect::BuffStrength
        | ItemConsumableEffect::BuffDexterity
        | ItemConsumableEffect::BuffIntelligence
        | ItemConsumableEffect::Teleport => {}
    }
}

fn consume_or_despawn_item(world: &mut World, player: Entity, item_entity: Entity) {
    let has_more = world
        .get::<Item>(item_entity)
        .is_some_and(|item| item.amount > 1);
    if has_more && let Some(mut stats) = world.get_mut::<ConsumableStats>(item_entity) {
        stats.charges = 1;
    }

    if let Err(err) = consume_backpack_item_entity(world, player, item_entity, 1) {
        warn!(
            player = ?player,
            item = ?item_entity,
            error = %err,
            "消耗品扣減／移除失敗"
        );
    }
}

/// 系統：消費雙擊物品事件（[`ItemUsedEvent`]），執行藥水／食物等消耗品效果。
///
/// 非消耗品事件直接忽略，不影響捲軸、任務或背包／銀行既有流程。
pub fn consumable_use_system(world: &mut World) {
    world.init_resource::<ConsumableUseEventCursor>();
    let events: Vec<(Entity, Entity, u32)> =
        world.resource_scope(|world, mut cursor: Mut<ConsumableUseEventCursor>| {
            let Some(msgs) = world.get_resource::<Messages<ItemUsedEvent>>() else {
                return Vec::new();
            };
            cursor
                .0
                .read(msgs)
                .map(|ev| (ev.entity, ev.item_entity, ev.item_id))
                .collect()
        });
    if events.is_empty() {
        return;
    }

    for (player, item_entity, event_item_id) in events {
        if world.get_entity(item_entity).is_err() {
            continue;
        }
        let Some(resolved) = resolve_consumable_use(world, player, item_entity, event_item_id)
        else {
            continue;
        };

        apply_consumable_effect(world, player, resolved.effect, resolved.potency);

        if resolved.exhausted {
            consume_or_despawn_item(world, player, item_entity);
        }

        if let Some(session_id) = world.get::<SessionLink>(player).map(|s| s.session_id) {
            send_sys_message(world, session_id, resolved.message);
        }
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
            damage_bonus: 0,
            hit_chance_bonus: 0,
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

    #[test]
    fn test_consumable_use_heal_potion_and_despawn() {
        use super::super::inventory::Container;
        use crate::core::ecs::components::Player;
        use crate::core::item_network::{ItemLocation, PlayerEquipment};
        use crate::core::network_bridge::{SessionId, create_network_bridge};

        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();
        let (_net_tx, net_bridge) = create_network_bridge(8, 64);
        world.insert_resource(net_bridge);

        let backpack = world.spawn(Container::default()).id();
        let player = world
            .spawn((
                Player::default(),
                CombatStats {
                    hit_points: 40,
                    max_hit_points: 100,
                    ..Default::default()
                },
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    ..Default::default()
                },
                SessionLink {
                    session_id: SessionId(7),
                    player_serial: 7,
                    persistent_entity_id: 7,
                },
            ))
            .id();
        let potion = world
            .spawn((
                Item {
                    item_id: 0x0F0C,
                    amount: 1,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        if let Some(mut cont) = world.get_mut::<Container>(backpack) {
            cont.items.push(potion);
        }

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: potion,
            item_id: 0x0F0C,
            timestamp: Instant::now(),
        });

        consumable_use_system(&mut world);

        let stats = world.get::<CombatStats>(player).unwrap();
        assert_eq!(stats.hit_points, 70);
        assert!(world.get_entity(potion).is_err());
        assert!(!world.get::<Container>(backpack).unwrap().items.contains(&potion));
    }

    #[test]
    fn test_consumable_use_food_stamina_and_stack() {
        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();

        let player = world
            .spawn(CombatStats {
                stamina: 50,
                max_stamina: 100,
                ..Default::default()
            })
            .id();
        let bread = world
            .spawn(Item {
                item_id: 0x103B,
                amount: 2,
                ..Default::default()
            })
            .id();

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: bread,
            item_id: 0x103B,
            timestamp: Instant::now(),
        });

        consumable_use_system(&mut world);

        assert_eq!(world.get::<CombatStats>(player).unwrap().stamina, 70);
        assert_eq!(world.get::<Item>(bread).unwrap().amount, 1);
    }

    #[test]
    fn test_consumable_use_cure_potion_clears_poison() {
        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();

        let mut mobile = Mobile::default();
        mobile.poison(3, 1000);
        let player = world.spawn(mobile).id();
        let cure = world
            .spawn(Item {
                item_id: 0x0F07,
                amount: 1,
                ..Default::default()
            })
            .id();

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: cure,
            item_id: 0x0F07,
            timestamp: Instant::now(),
        });

        consumable_use_system(&mut world);

        assert!(!world.get::<Mobile>(player).unwrap().is_poisoned());
        assert!(world.get_entity(cure).is_err());
    }

    #[test]
    fn test_consumable_use_stats_charges_and_ignores_non_consumable() {
        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();

        let player = world
            .spawn(CombatStats {
                mana: 10,
                max_mana: 50,
                ..Default::default()
            })
            .id();
        let mana_elixir = world
            .spawn((
                Item {
                    amount: 1,
                    ..Default::default()
                },
                ConsumableStats {
                    effect_type: ConsumableEffect::ManaRestore,
                    potency: 25,
                    duration: Duration::from_secs(0),
                    cooldown: Duration::from_secs(0),
                    stack_size: 1,
                    charges: 2,
                    last_used: None,
                },
            ))
            .id();
        let scroll = world
            .spawn(Item {
                item_id: 0x1F2D,
                amount: 1,
                ..Default::default()
            })
            .id();

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: scroll,
            item_id: 0x1F2D,
            timestamp: Instant::now(),
        });
        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: mana_elixir,
            item_id: 0,
            timestamp: Instant::now(),
        });

        consumable_use_system(&mut world);

        assert_eq!(world.get::<CombatStats>(player).unwrap().mana, 35);
        assert_eq!(world.get::<ConsumableStats>(mana_elixir).unwrap().charges, 1);
        assert!(world.get_entity(scroll).is_ok());

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: mana_elixir,
            item_id: 0,
            timestamp: Instant::now(),
        });
        consumable_use_system(&mut world);

        assert_eq!(world.get::<CombatStats>(player).unwrap().mana, 50);
        assert!(world.get_entity(mana_elixir).is_err());
    }

    #[test]
    fn test_consumable_use_sends_stat_packets_and_delete_object() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use super::super::inventory::Container;
        use crate::core::ecs::components::Player;
        use crate::core::item_network::{ItemLocation, PlayerEquipment};
        use crate::core::network_bridge::{SessionId, create_network_bridge};

        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();
        world.init_resource::<EntityMappingManager>();
        let (_net_tx, mut net_bridge) = create_network_bridge(8, 64);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(64);
        let sid = SessionId(7);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345);
        net_bridge.register_session(sid, addr, out_tx);
        world.insert_resource(net_bridge);

        let backpack = world.spawn(Container::default()).id();
        let mut mobile = Mobile::default();
        mobile.poison(2, 100);
        let player = world
            .spawn((
                Player::default(),
                mobile,
                CombatStats {
                    hit_points: 40,
                    max_hit_points: 100,
                    mana: 20,
                    max_mana: 80,
                    stamina: 30,
                    max_stamina: 90,
                    ..Default::default()
                },
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    ..Default::default()
                },
                SessionLink {
                    session_id: sid,
                    player_serial: 0x0000_0007,
                    persistent_entity_id: 7,
                },
            ))
            .id();
        let player_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(player);

        let heal_potion = world
            .spawn((
                Item {
                    item_id: 0x0F0C,
                    amount: 1,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let heal_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(heal_potion);

        let mana_elixir = world
            .spawn((
                Item {
                    amount: 1,
                    ..Default::default()
                },
                ConsumableStats {
                    effect_type: ConsumableEffect::ManaRestore,
                    potency: 25,
                    duration: Duration::from_secs(0),
                    cooldown: Duration::from_secs(0),
                    stack_size: 1,
                    charges: 1,
                    last_used: None,
                },
            ))
            .id();

        let refresh_potion = world
            .spawn((
                Item {
                    item_id: 0x0F0B,
                    amount: 2,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let _refresh_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(refresh_potion);

        let cure_potion = world
            .spawn((
                Item {
                    item_id: 0x0F07,
                    amount: 1,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        for (item_entity, item_id) in [
            (heal_potion, 0x0F0C_u32),
            (mana_elixir, 0),
            (refresh_potion, 0x0F0B),
            (cure_potion, 0x0F07),
        ] {
            world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
                entity: player,
                item_entity,
                item_id,
                timestamp: Instant::now(),
            });
        }

        consumable_use_system(&mut world);

        assert!(world.resource::<EntityMappingManager>().get_serial(heal_potion).is_none());
        assert_eq!(world.get::<Item>(refresh_potion).unwrap().amount, 1);

        let mut packets = Vec::new();
        while let Ok(ev) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }

        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::UpdateHealth { serial, max_hp: 100, hp: 70 } if *serial == player_serial
        )));
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMana { serial, max_mana: 80, mana: 45 } if *serial == player_serial
        )));
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::UpdateStamina { serial, max_stamina: 90, stamina: 65 } if *serial == player_serial
        )));
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject { serial } if *serial == heal_serial
        )));
        assert!(packets.iter().any(|p| matches!(p, UoPacket::AddToContainer(_))));
        assert_eq!(
            packets
                .iter()
                .filter(|p| matches!(p, UoPacket::UpdateHealth { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn test_consumable_use_poison_potion_and_item_id_mapping() {
        assert_eq!(
            consumable_spec_by_item_id(0x0F06).map(|s| s.effect_type),
            Some(ItemConsumableEffect::BuffStrength)
        );
        assert_eq!(
            consumable_spec_by_item_id(0x0F08).map(|s| s.effect_type),
            Some(ItemConsumableEffect::BuffDexterity)
        );
        assert_eq!(
            consumable_spec_by_item_id(0x0F09).map(|s| s.effect_type),
            Some(ItemConsumableEffect::BuffStrength)
        );
        assert_eq!(
            consumable_spec_by_item_id(0x0F0A).map(|s| s.effect_type),
            Some(ItemConsumableEffect::Poison)
        );
        assert!(consumable_spec_by_item_id(0x0F0D).is_none());

        let mut world = World::new();
        world.init_resource::<Messages<ItemUsedEvent>>();

        let player = world.spawn(Mobile::default()).id();
        let poison_potion = world
            .spawn(Item {
                item_id: 0x0F0A,
                amount: 1,
                ..Default::default()
            })
            .id();

        world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
            entity: player,
            item_entity: poison_potion,
            item_id: 0x0F0A,
            timestamp: Instant::now(),
        });

        consumable_use_system(&mut world);

        assert!(world.get::<Mobile>(player).unwrap().is_poisoned());
        assert!(world.get_entity(poison_potion).is_err());
    }
}
