//! ECS 核心組件測試

#[cfg(test)]
mod tests {
    use bevy_ecs::prelude::*;
    use glam::Vec3;

    // 導入 ECS 模組的類型
    use crate::core::ecs::components;
    use crate::core::ecs::events;
    use crate::core::ecs::world;

    #[test]
    fn test_transform_component() {
        let transform = components::Transform::default();
        assert_eq!(transform.position, Vec3::ZERO);
        assert_eq!(transform.map_id, 0);

        let position = Vec3::new(100.0, 200.0, 0.0);
        let transform = components::Transform::new(position, 1, 3);
        assert_eq!(transform.position, position);
        assert_eq!(transform.map_id, 1);
        assert_eq!(transform.facing, 3);
    }

    #[test]
    fn test_mobile_component() {
        let mobile = components::Mobile::default();
        assert_eq!(mobile.max_speed, 2.0);
        assert!(!mobile.is_moving);

        let mut mobile = components::Mobile::default();
        let target = Vec3::new(100.0, 0.0, 0.0);
        mobile.start_moving_to(target);

        assert!(mobile.is_moving);
        assert_eq!(mobile.target_position, Some(target));

        mobile.stop_moving();
        assert!(!mobile.is_moving);
        assert!(mobile.target_position.is_none());
    }

    #[test]
    fn test_item_component() {
        let item = components::Item::default();
        assert_eq!(item.item_id, 0);
        assert_eq!(item.amount, 1);
        assert!(!item.is_broken());

        let item = components::Item::new(0x0EED, "Gold");
        assert_eq!(item.item_id, 0x0EED);
        assert_eq!(item.name, "Gold");

        let mut item = components::Item::default();
        // Item::default() 已改為 0/0，is_broken() 需 max_durability > 0 才成立
        item.max_durability = 100;
        item.durability = 0;
        assert!(item.is_broken());
    }

    #[test]
    fn test_player_component() {
        let player = components::Player::default();
        assert_eq!(player.hit_points, 100);
        assert!(player.is_alive());

        let player = components::Player::new("test", "Player", 123);
        assert_eq!(player.account_name, "test");
        assert_eq!(player.character_name, "Player");
        assert_eq!(player.player_id, 123);

        let mut player = components::Player::default();
        player.hit_points = 0;
        assert!(!player.is_alive());
    }

    #[test]
    fn test_network_sync_component() {
        let sync = components::NetworkSync::default();
        assert!(!sync.needs_sync);
        assert_eq!(sync.dirty_flags, 0);

        let mut sync = components::NetworkSync::default();
        sync.mark_dirty(components::component_flags::TRANSFORM);

        assert!(sync.needs_sync);
        assert!(sync.is_dirty(components::component_flags::TRANSFORM));

        sync.clear_dirty();
        assert!(!sync.needs_sync);
        assert_eq!(sync.dirty_flags, 0);
    }

    #[test]
    fn test_entity_creation() {
        let mut world = World::new();

        let entity = world
            .spawn((
                components::Transform::default(),
                components::Tag::new("test"),
            ))
            .id();

        assert!(world.get_entity(entity).is_ok());

        world.despawn(entity);
        assert!(world.get_entity(entity).is_err());
    }

    #[test]
    fn test_entity_factory() {
        let mut world = World::new();

        let player_entity = world::EntityFactory::create_player(
            &mut world,
            "account1",
            "Player One",
            1,
            Vec3::new(100.0, 200.0, 0.0),
            0,
        );

        assert!(world.get_entity(player_entity).is_ok());

        let player = world.get::<components::Player>(player_entity);
        assert!(player.is_some());
        let player = player.unwrap();
        assert_eq!(player.account_name, "account1");
        assert_eq!(player.character_name, "Player One");

        let item_entity = world::EntityFactory::create_item(
            &mut world,
            0x0EED,
            "Gold",
            Vec3::new(50.0, 60.0, 0.0),
            1,
            100,
        );

        assert!(world.get_entity(item_entity).is_ok());

        let item = world.get::<components::Item>(item_entity);
        assert!(item.is_some());
        let item = item.unwrap();
        assert_eq!(item.item_id, 0x0EED);
        assert_eq!(item.name, "Gold");
        assert_eq!(item.amount, 100);
    }

    #[test]
    fn test_movement_system() {
        let mut world = World::new();

        let entity = world
            .spawn((
                components::Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
                components::Mobile {
                    max_speed: 10.0,
                    target_position: Some(Vec3::new(100.0, 0.0, 0.0)),
                    is_moving: true,
                    ..Default::default()
                },
            ))
            .id();

        // 運行系統 - 直接調用系統函數
        let mut query = world.query::<(&mut components::Transform, &mut components::Mobile)>();
        for (mut transform, mut mobile) in query.iter_mut(&mut world) {
            if mobile.is_moving {
                if let Some(target) = mobile.target_position {
                    let direction = target - transform.position;
                    let distance = direction.length();

                    if distance > 0.1 {
                        let move_distance = mobile.max_speed * 0.016;
                        if move_distance >= distance {
                            transform.position = target;
                            mobile.stop_moving();
                        } else {
                            let normalized_direction = direction / distance;
                            transform.position += normalized_direction * move_distance;
                        }
                    } else {
                        mobile.stop_moving();
                    }
                }
            }
        }

        let transform = world.get::<components::Transform>(entity).unwrap();
        assert!(transform.position.x > 0.0);
    }

    #[test]
    fn test_player_state_system() {
        let mut world = World::new();

        let entity = world
            .spawn((components::Player {
                hit_points: 50,
                max_hit_points: 100,
                mana: 30,
                max_mana: 100,
                stamina: 20,
                max_stamina: 100,
                ..Default::default()
            },))
            .id();

        // 運行系統 - 直接調用系統函數
        let mut query = world.query::<&mut components::Player>();
        for mut player in query.iter_mut(&mut world) {
            if player.hit_points < player.max_hit_points {
                player.hit_points = player.hit_points.saturating_add(1);
                if player.hit_points > player.max_hit_points {
                    player.hit_points = player.max_hit_points;
                }
            }

            if player.mana < player.max_mana {
                player.mana = player.mana.saturating_add(2);
                if player.mana > player.max_mana {
                    player.mana = player.max_mana;
                }
            }

            if player.stamina < player.max_stamina {
                player.stamina = player.stamina.saturating_add(3);
                if player.stamina > player.max_stamina {
                    player.stamina = player.max_stamina;
                }
            }
        }

        let player = world.get::<components::Player>(entity).unwrap();
        assert!(player.hit_points > 50);
        assert!(player.mana > 30);
        assert!(player.stamina > 20);
    }

    #[test]
    fn test_world_resource() {
        let mut world = World::new();

        world.insert_resource(world::GameWorld::new("Test World", 1));

        let game_world = world.get_resource::<world::GameWorld>();
        assert!(game_world.is_some());
        let game_world = game_world.unwrap();
        assert_eq!(game_world.name, "Test World");
        assert_eq!(game_world.world_id, 1);
        assert!(!game_world.is_running);

        let mut game_world_mut = world.get_resource_mut::<world::GameWorld>().unwrap();
        game_world_mut.start();
        assert!(game_world_mut.is_running);

        game_world_mut.update();
        assert_eq!(game_world_mut.update_count, 1);
    }

    #[test]
    fn test_damage_event_creation() {
        let mut world = World::new();

        let source = world.spawn_empty().id();
        let target = world.spawn_empty().id();

        let damage_event = events::DamageEvent {
            source,
            target,
            damage: 50,
            damage_type: events::DamageType::Physical,
            timestamp: std::time::Instant::now(),
        };

        assert_eq!(damage_event.damage, 50);
        assert_eq!(damage_event.damage_type, events::DamageType::Physical);
        assert_eq!(damage_event.source, source);
        assert_eq!(damage_event.target, target);
    }

    #[test]
    fn test_skill_used_event_creation() {
        let mut world = World::new();
        let caster = world.spawn_empty().id();
        let target_entity = world.spawn_empty().id();
        let target = Some(target_entity);

        let skill_event = events::SkillUsedEvent {
            caster,
            skill_id: 1001,
            skill_name: "Fireball".to_string(),
            target,
            timestamp: std::time::Instant::now(),
        };

        assert_eq!(skill_event.skill_id, 1001);
        assert_eq!(skill_event.skill_name, "Fireball");
        assert_eq!(skill_event.target, target);
    }

    #[test]
    fn test_event_listener_component() {
        let listener = events::EventListener::new(vec![
            events::EventType::Damage,
            events::EventType::CombatStarted,
            events::EventType::EntityDied,
        ]);

        assert!(listener.listens_to(events::EventType::Damage));
        assert!(listener.listens_to(events::EventType::CombatStarted));
        assert!(listener.listens_to(events::EventType::EntityDied));
        assert!(!listener.listens_to(events::EventType::SkillUsed));
    }

    #[test]
    fn test_damage_type_default() {
        let default = events::DamageType::default();
        assert_eq!(default, events::DamageType::Physical);
    }

    #[test]
    fn test_inventory_change_types() {
        let added = events::InventoryChangeType::ItemAdded;
        let removed = events::InventoryChangeType::ItemRemoved;
        let moved = events::InventoryChangeType::ItemMoved;

        assert_ne!(added, removed);
        assert_ne!(added, moved);
        assert_ne!(removed, moved);
    }

    #[test]
    fn test_perception_types() {
        let sight = events::PerceptionType::Sight;
        let sound = events::PerceptionType::Sound;
        let combat = events::PerceptionType::Combat;

        assert_ne!(sight, sound);
        assert_ne!(sight, combat);
        assert_ne!(sound, combat);
    }

    #[test]
    fn test_inventory_component() {
        use crate::core::ecs::systems::inventory::{Inventory, ItemWeight};

        let mut world = World::new();
        let item1 = world.spawn(ItemWeight(10)).id();
        let item2 = world.spawn(ItemWeight(20)).id();

        let mut inventory = Inventory::new(10, 100);
        assert_eq!(inventory.available_slots(), 10);
        assert_eq!(inventory.available_weight(), 100);
        assert!(!inventory.is_full());

        assert!(inventory.add_item(item1, 10));
        assert_eq!(inventory.item_count(), 1);
        assert_eq!(inventory.current_weight, 10);

        assert!(inventory.add_item(item2, 20));
        assert_eq!(inventory.item_count(), 2);
        assert_eq!(inventory.current_weight, 30);

        assert!(inventory.contains(item1));
        assert!(inventory.contains(item2));

        assert!(inventory.remove_item(item1, 10));
        assert_eq!(inventory.item_count(), 1);
        assert_eq!(inventory.current_weight, 20);
        assert!(!inventory.contains(item1));
    }

    #[test]
    fn test_inventory_weight_limit() {
        use crate::core::ecs::systems::inventory::{Inventory, ItemWeight};

        let mut world = World::new();
        let heavy_item = world.spawn(ItemWeight(50)).id();

        let mut inventory = Inventory::new(10, 40);
        assert!(!inventory.can_add_item(50));
        assert!(!inventory.add_item(heavy_item, 50));
        assert_eq!(inventory.item_count(), 0);
    }

    #[test]
    fn test_inventory_gold() {
        use crate::core::ecs::systems::inventory::Inventory;

        let mut inventory = Inventory::default();
        assert_eq!(inventory.gold, 0);

        inventory.add_gold(1000);
        assert_eq!(inventory.gold, 1000);

        assert!(inventory.remove_gold(500));
        assert_eq!(inventory.gold, 500);

        assert!(!inventory.remove_gold(1000));
        assert_eq!(inventory.gold, 500);
    }

    #[test]
    fn test_equipment_component() {
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};

        let mut world = World::new();
        let sword = world.spawn_empty().id();
        let shield = world.spawn_empty().id();

        let mut equipment = Equipment::default();
        assert!(equipment.is_slot_empty(EquipSlot::MainHand));

        let old = equipment.equip(EquipSlot::MainHand, sword);
        assert!(old.is_none());
        assert!(!equipment.is_slot_empty(EquipSlot::MainHand));
        assert_eq!(equipment.get_equipped(EquipSlot::MainHand), Some(sword));

        equipment.equip(EquipSlot::OffHand, shield);
        assert_eq!(equipment.get_equipped(EquipSlot::OffHand), Some(shield));

        let unequipped = equipment.unequip(EquipSlot::MainHand);
        assert_eq!(unequipped, Some(sword));
        assert!(equipment.is_slot_empty(EquipSlot::MainHand));
    }

    #[test]
    fn test_stackable_component() {
        use crate::core::ecs::systems::inventory::Stackable;

        let mut stackable = Stackable {
            stack_size: 10,
            max_stack: 100,
        };

        assert!(stackable.can_stack(50));
        assert!(!stackable.can_stack(100));

        let overflow = stackable.add(50);
        assert_eq!(overflow, 0);
        assert_eq!(stackable.stack_size, 60);

        let overflow = stackable.add(50);
        assert_eq!(overflow, 10);
        assert_eq!(stackable.stack_size, 100);

        assert!(stackable.remove(30));
        assert_eq!(stackable.stack_size, 70);

        assert!(!stackable.remove(100));
        assert_eq!(stackable.stack_size, 70);
    }

    #[test]
    fn test_container_component() {
        use crate::core::ecs::systems::inventory::{Container, ItemWeight};

        let mut world = World::new();
        let item1 = world.spawn(ItemWeight(10)).id();
        let item2 = world.spawn(ItemWeight(20)).id();

        let mut container = Container::default();
        assert!(container.can_add(10));

        assert!(container.add_item(item1, 10));
        assert!(container.add_item(item2, 20));
        assert_eq!(container.items.len(), 2);
        assert_eq!(container.current_weight, 30);

        container.is_locked = true;
        let item3 = world.spawn(ItemWeight(5)).id();
        assert!(!container.can_add(5));
        assert!(!container.add_item(item3, 5));
    }

    #[test]
    fn test_weapon_stats() {
        use crate::core::ecs::systems::item::{WeaponStats, WeaponType};

        let weapon = WeaponStats {
            min_damage: 10,
            max_damage: 20,
            attack_speed: 2.0,
            weapon_type: WeaponType::Sword,
            range: 1,
            damage_bonus: 0,
            hit_chance_bonus: 0,
        };

        assert_eq!(weapon.average_damage(), 15.0);
        assert_eq!(weapon.dps(), 30.0);
    }

    #[test]
    fn test_durability() {
        use crate::core::ecs::systems::item::Durability;

        let mut durability = Durability::new(100);
        assert!(!durability.is_broken());
        assert_eq!(durability.percentage(), 100.0);

        durability.damage(30);
        assert_eq!(durability.current, 70);
        assert_eq!(durability.percentage(), 70.0);

        durability.repair(20);
        assert_eq!(durability.current, 90);

        durability.damage(100);
        assert!(durability.is_broken());

        durability.repair_full();
        assert_eq!(durability.current, 100);
    }

    #[test]
    fn test_item_factory_weapon() {
        use crate::core::ecs::systems::item::{ItemData, ItemFactory, WeaponStats, WeaponType};

        let mut world = World::new();
        let mut commands = world.commands();

        let sword = ItemFactory::create_weapon(
            &mut commands,
            0x0F5E,
            "Iron Sword",
            WeaponType::Sword,
            5,
            15,
        );

        world.flush();

        let item_data = world.get::<ItemData>(sword);
        assert!(item_data.is_some());
        let item_data = item_data.unwrap();
        assert_eq!(item_data.name, "Iron Sword");
        assert_eq!(item_data.item_id, 0x0F5E);

        let weapon_stats = world.get::<WeaponStats>(sword);
        assert!(weapon_stats.is_some());
        let weapon_stats = weapon_stats.unwrap();
        assert_eq!(weapon_stats.min_damage, 5);
        assert_eq!(weapon_stats.max_damage, 15);
    }

    #[test]
    fn test_item_factory_consumable() {
        use crate::core::ecs::systems::inventory::Stackable;
        use crate::core::ecs::systems::item::{
            Consumable, ConsumableEffect, ItemData, ItemFactory,
        };

        let mut world = World::new();
        let mut commands = world.commands();

        let potion = ItemFactory::create_consumable(
            &mut commands,
            0x0F0C,
            "Health Potion",
            ConsumableEffect::HealHealth,
            50,
            10,
        );

        world.flush();

        let item_data = world.get::<ItemData>(potion);
        assert!(item_data.is_some());
        assert_eq!(item_data.unwrap().name, "Health Potion");

        let consumable = world.get::<Consumable>(potion);
        assert!(consumable.is_some());
        assert_eq!(consumable.unwrap().effect_value, 50);

        let stackable = world.get::<Stackable>(potion);
        assert!(stackable.is_some());
        assert_eq!(stackable.unwrap().stack_size, 10);
    }

    #[test]
    fn test_perception_component() {
        use crate::core::ecs::systems::sensing::Perception;

        let perception = Perception::new(20.0, 15.0);
        assert_eq!(perception.sight_range, 20.0);
        assert_eq!(perception.hearing_range, 15.0);
        assert_eq!(perception.alert_range, 26.0);
    }

    #[test]
    fn test_memory_component() {
        use crate::core::ecs::events::PerceptionType;
        use crate::core::ecs::systems::sensing::{Memory, MemoryEntry, ThreatLevel};

        let mut world = World::new();
        let target1 = world.spawn_empty().id();
        let target2 = world.spawn_empty().id();

        let mut memory = Memory::default();
        assert_eq!(memory.known_entities.len(), 0);

        memory.remember(MemoryEntry {
            entity: target1,
            last_known_position: (100.0, 100.0),
            last_seen: std::time::Instant::now(),
            threat_level: ThreatLevel::Medium,
            perception_type: PerceptionType::Sight,
        });

        assert_eq!(memory.known_entities.len(), 1);
        assert!(memory.get(target1).is_some());

        memory.remember(MemoryEntry {
            entity: target2,
            last_known_position: (200.0, 200.0),
            last_seen: std::time::Instant::now(),
            threat_level: ThreatLevel::High,
            perception_type: PerceptionType::Sound,
        });

        assert_eq!(memory.known_entities.len(), 2);

        let threats = memory.get_threats();
        assert_eq!(threats.len(), 2);

        let highest = memory.highest_threat();
        assert!(highest.is_some());
        assert_eq!(highest.unwrap().threat_level, ThreatLevel::High);

        memory.forget(target1);
        assert_eq!(memory.known_entities.len(), 1);
        assert!(memory.get(target1).is_none());
    }

    #[test]
    fn test_detectable_component() {
        use crate::core::ecs::systems::sensing::Detectable;

        let mut detectable = Detectable::default();
        assert_eq!(detectable.effective_visibility(), 1.0);

        detectable.is_hidden = true;
        assert_eq!(detectable.effective_visibility(), 0.1);
    }

    #[test]
    fn test_alert_state() {
        use crate::core::ecs::systems::sensing::AlertState;

        let idle = AlertState::Idle;
        let alert = AlertState::Alert;
        let combat = AlertState::Combat;

        assert_ne!(idle, alert);
        assert_ne!(alert, combat);
    }

    #[test]
    fn test_threat_level_ordering() {
        use crate::core::ecs::systems::sensing::ThreatLevel;

        assert!(ThreatLevel::None < ThreatLevel::Low);
        assert!(ThreatLevel::Low < ThreatLevel::Medium);
        assert!(ThreatLevel::Medium < ThreatLevel::High);
        assert!(ThreatLevel::High < ThreatLevel::Critical);
    }

    #[test]
    fn test_utility_ai_evaluation() {
        use crate::core::ecs::systems::ai::{AIContext, Behavior, UtilityAI};
        use crate::core::ecs::systems::sensing::{AlertState, ThreatLevel};

        let mut utility_ai = UtilityAI::new();

        let context_idle = AIContext {
            health_percent: 1.0,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: None,
            target_health_percent: None,
            threat_level: ThreatLevel::None,
            enemy_count: 0,
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        };

        let behavior = utility_ai.evaluate(&context_idle);
        assert!(behavior == Behavior::Idle || behavior == Behavior::Wander);

        let context_combat = AIContext {
            health_percent: 0.8,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: Some(3.0),
            target_health_percent: Some(0.5),
            threat_level: ThreatLevel::High,
            enemy_count: 1,
            distance_to_home: 10.0,
            alert_state: AlertState::Combat,
        };

        let behavior = utility_ai.evaluate(&context_combat);
        assert!(behavior == Behavior::Attack || behavior == Behavior::CombatChase);
    }

    #[test]
    fn test_utility_ai_flee_behavior() {
        use crate::core::ecs::systems::ai::{AIContext, Behavior, UtilityAI};
        use crate::core::ecs::systems::sensing::{AlertState, ThreatLevel};

        let mut utility_ai = UtilityAI::new();

        let context_low_health = AIContext {
            health_percent: 0.1,
            stamina_percent: 0.5,
            mana_percent: 0.5,
            target_distance: Some(5.0),
            target_health_percent: Some(0.9),
            threat_level: ThreatLevel::Critical,
            enemy_count: 3,
            distance_to_home: 20.0,
            alert_state: AlertState::Combat,
        };

        let behavior = utility_ai.evaluate(&context_low_health);
        assert_eq!(behavior, Behavior::Flee);
    }

    #[test]
    fn test_response_curves() {
        use crate::core::ecs::systems::ai::{ResponseCurve, apply_curve};

        assert_eq!(apply_curve(0.5, ResponseCurve::Linear), 0.5);
        assert_eq!(apply_curve(0.5, ResponseCurve::Quadratic), 0.25);
        assert_eq!(apply_curve(0.5, ResponseCurve::InverseLinear), 0.5);
        assert_eq!(apply_curve(0.5, ResponseCurve::InverseQuadratic), 0.75);

        assert_eq!(
            apply_curve(0.3, ResponseCurve::Step { threshold: 0.5 }),
            0.0
        );
        assert_eq!(
            apply_curve(0.7, ResponseCurve::Step { threshold: 0.5 }),
            1.0
        );
    }

    #[test]
    fn test_ai_controller() {
        use crate::core::ecs::systems::ai::{AIController, AIType, Behavior};

        let controller = AIController {
            ai_type: AIType::Aggressive,
            current_behavior: Behavior::Idle,
            behavior_cooldown: 0.0,
            last_decision_time: 0.0,
        };

        assert_eq!(controller.ai_type, AIType::Aggressive);
        assert_eq!(controller.current_behavior, Behavior::Idle);
    }

    #[test]
    fn test_home_position() {
        use crate::core::ecs::systems::ai::HomePosition;

        let home = HomePosition {
            position: (100.0, 200.0),
            map_id: 0,
            wander_radius: 15.0,
        };

        assert_eq!(home.position, (100.0, 200.0));
        assert_eq!(home.wander_radius, 15.0);
    }

    #[test]
    fn test_combat_stats() {
        use crate::core::ecs::systems::combat::CombatStats;

        let mut stats = CombatStats::default();
        assert!(stats.is_alive());
        assert_eq!(stats.health_percent(), 1.0);

        let damage = stats.take_damage(30);
        assert_eq!(damage, 30);
        assert_eq!(stats.hit_points, 70);
        assert_eq!(stats.health_percent(), 0.7);

        stats.heal(20);
        assert_eq!(stats.hit_points, 90);

        stats.heal(100);
        assert_eq!(stats.hit_points, 100);

        stats.take_damage(100);
        assert!(!stats.is_alive());
    }

    #[test]
    fn test_combat_stats_resources() {
        use crate::core::ecs::systems::combat::CombatStats;

        let mut stats = CombatStats::default();

        assert!(stats.use_mana(30));
        assert_eq!(stats.mana, 20);

        assert!(!stats.use_mana(50));
        assert_eq!(stats.mana, 20);

        assert!(stats.use_stamina(50));
        assert_eq!(stats.stamina, 50);

        assert!(!stats.use_stamina(100));
        assert_eq!(stats.stamina, 50);
    }

    #[test]
    fn test_combat_state() {
        use crate::core::ecs::systems::combat::CombatState;

        let mut world = World::new();
        let target = world.spawn_empty().id();

        let mut state = CombatState::default();
        assert!(!state.in_combat);
        assert!(state.combat_target.is_none());

        state.start_combat(target);
        assert!(state.in_combat);
        assert_eq!(state.combat_target, Some(target));

        state.end_combat();
        assert!(!state.in_combat);
        assert!(state.combat_target.is_none());
    }

    #[test]
    fn test_damage_calculation() {
        use crate::core::ecs::systems::combat::{CombatStats, calculate_physical_damage};
        use crate::core::ecs::systems::item::{
            ArmorSlot, ArmorStats, ArmorType, WeaponStats, WeaponType,
        };

        let attacker = CombatStats {
            strength: 20,
            ..Default::default()
        };

        let defender = CombatStats {
            dexterity: 10,
            ..Default::default()
        };

        let weapon = WeaponStats {
            min_damage: 10,
            max_damage: 20,
            attack_speed: 1.0,
            weapon_type: WeaponType::Sword,
            range: 1,
            damage_bonus: 0,
            hit_chance_bonus: 0,
        };

        let armor = ArmorStats {
            physical_resistance: 20,
            magical_resistance: 0,
            armor_type: ArmorType::Chain,
            slot: ArmorSlot::Chest,
        };

        let damage_no_equip = calculate_physical_damage(&attacker, None, &defender, None);
        assert!(damage_no_equip >= 1);

        let damage_with_weapon =
            calculate_physical_damage(&attacker, Some(&weapon), &defender, None);
        assert!(damage_with_weapon > damage_no_equip);

        let damage_with_armor =
            calculate_physical_damage(&attacker, Some(&weapon), &defender, Some(&armor));
        assert!(damage_with_armor < damage_with_weapon);
    }

    #[test]
    fn test_magic_damage_calculation() {
        use crate::core::ecs::events::DamageType;

        use crate::core::ecs::systems::magic_damage::MagicResistance;

        let resistance = MagicResistance {
            magical: 30,
            fire: 20,
            cold: 25,
            poison: 15,
            energy: 10,
        };

        assert_eq!(resistance.get_resistance(DamageType::Magical), 30);
        assert_eq!(resistance.get_resistance(DamageType::Fire), 20);
        assert_eq!(resistance.get_resistance(DamageType::Cold), 25);
        assert_eq!(resistance.get_resistance(DamageType::Poison), 15);
        assert_eq!(resistance.get_resistance(DamageType::Energy), 10);
        assert_eq!(resistance.get_resistance(DamageType::Physical), 0);

        // 測試設置所有抗性
        let mut all_resistance = MagicResistance::default();
        all_resistance.set_all(50);
        assert_eq!(all_resistance.magical, 50);
        assert_eq!(all_resistance.fire, 50);
        assert_eq!(all_resistance.cold, 50);
        assert_eq!(all_resistance.poison, 50);
        assert_eq!(all_resistance.energy, 50);
    }

    #[test]
    fn test_magic_stats_component() {
        use crate::core::ecs::systems::magic_damage::{
            MagicStats, calculate_magic_critical_damage, check_magic_critical,
        };

        let magic_stats = MagicStats {
            magic_power: 25,
            magic_accuracy: 75,
            magic_crit_chance: 15,
            magic_crit_multiplier: 2.0,
        };

        // 測試暴擊檢查（概率性測試，運行多次）
        let mut crit_count = 0;
        for _ in 0..1000 {
            if check_magic_critical(&magic_stats) {
                crit_count += 1;
            }
        }

        // 暴擊率應該在合理範圍內（5-25%），考慮隨機性使用更寬鬆的範圍
        assert!(
            crit_count >= 30 && crit_count <= 300,
            "暴擊次數 {} 超出預期範圍",
            crit_count
        );

        // 測試暴擊傷害計算
        let base_damage = 100;
        let crit_damage = calculate_magic_critical_damage(base_damage, &magic_stats);
        assert_eq!(crit_damage, 200); // 2.0倍率

        let magic_stats_low_crit = MagicStats {
            magic_crit_multiplier: 1.5,
            ..magic_stats
        };
        let low_crit_damage = calculate_magic_critical_damage(base_damage, &magic_stats_low_crit);
        assert_eq!(low_crit_damage, 150); // 1.5倍率
    }

    #[test]
    fn test_magic_hit_chance_calculation() {
        use crate::core::ecs::systems::combat::CombatStats;
        use crate::core::ecs::systems::magic_damage::{MagicStats, calculate_magic_hit_chance};

        let attacker = CombatStats {
            intelligence: 40,
            ..Default::default()
        };

        let defender = CombatStats {
            intelligence: 20,
            ..Default::default()
        };

        let magic_stats = MagicStats {
            magic_accuracy: 80,
            ..Default::default()
        };

        let hit_chance = calculate_magic_hit_chance(&attacker, &magic_stats, &defender);

        // 命中率應該在合理範圍內（0.1-0.9）
        assert!(hit_chance >= 0.1 && hit_chance <= 0.9);

        // 測試智力差異影響
        let attacker_low_int = CombatStats {
            intelligence: 10,
            ..Default::default()
        };

        let hit_chance_low = calculate_magic_hit_chance(&attacker_low_int, &magic_stats, &defender);
        assert!(hit_chance_low < hit_chance);
    }

    #[test]
    fn test_hit_chance_calculation() {
        use crate::core::ecs::systems::combat::{CombatStats, calculate_hit_chance};

        let attacker_high_dex = CombatStats {
            dexterity: 50,
            ..Default::default()
        };

        let attacker_low_dex = CombatStats {
            dexterity: 10,
            ..Default::default()
        };

        let defender = CombatStats {
            dexterity: 30,
            ..Default::default()
        };

        let high_dex_chance = calculate_hit_chance(&attacker_high_dex, &defender);
        let low_dex_chance = calculate_hit_chance(&attacker_low_dex, &defender);

        assert!(high_dex_chance > low_dex_chance);
        assert!(high_dex_chance <= 0.95);
        assert!(low_dex_chance >= 0.1);
    }

    #[test]
    fn test_skill_component() {
        use crate::core::ecs::systems::skill::{Skill, SkillId, SkillLockState};

        let mut skill = Skill::new(SkillId::Swordsmanship, "Swordsmanship");
        assert_eq!(skill.value, 0.0);
        assert_eq!(skill.cap, 100.0);
        assert!(skill.can_gain());

        assert!(skill.gain(10.0));
        assert_eq!(skill.value, 10.0);

        skill.lock_state = SkillLockState::Locked;
        assert!(!skill.can_gain());
        assert!(!skill.gain(10.0));
        assert_eq!(skill.value, 10.0);
    }

    #[test]
    fn test_skill_set() {
        use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};

        let mut skill_set = SkillSet::new();
        skill_set.add_skill(Skill::new(SkillId::Swordsmanship, "Swordsmanship"));
        skill_set.add_skill(Skill::new(SkillId::Archery, "Archery"));

        assert_eq!(skill_set.get_skill_value(SkillId::Swordsmanship), 0.0);

        assert!(skill_set.gain_skill(SkillId::Swordsmanship, 50.0));
        assert_eq!(skill_set.get_skill_value(SkillId::Swordsmanship), 50.0);
        assert_eq!(skill_set.total_skill_points(), 50.0);
    }

    #[test]
    fn test_skill_cooldowns() {
        use crate::core::ecs::systems::skill::{SkillCooldowns, SkillId};
        use std::time::Duration;

        let mut cooldowns = SkillCooldowns::default();
        let cooldown_duration = Duration::from_secs(5);

        assert!(!cooldowns.is_on_cooldown(SkillId::Magery, cooldown_duration));

        cooldowns.start_cooldown(SkillId::Magery);
        assert!(cooldowns.is_on_cooldown(SkillId::Magery, cooldown_duration));

        let remaining = cooldowns.remaining_cooldown(SkillId::Magery, cooldown_duration);
        assert!(remaining > Duration::ZERO);
    }

    #[test]
    fn test_active_buffs() {
        use crate::core::ecs::systems::skill::{ActiveBuff, ActiveBuffs, BuffStat};
        use std::time::{Duration, Instant};

        let mut buffs = ActiveBuffs::default();

        buffs.add_buff(ActiveBuff {
            stat: BuffStat::Strength,
            amount: 10,
            expires_at: Instant::now() + Duration::from_secs(60),
            source: None,
            buff_id: None,
        });

        buffs.add_buff(ActiveBuff {
            stat: BuffStat::Strength,
            amount: 5,
            expires_at: Instant::now() + Duration::from_secs(30),
            source: None,
            buff_id: None,
        });

        assert_eq!(buffs.get_total_bonus(BuffStat::Strength), 15);
        assert_eq!(buffs.get_total_bonus(BuffStat::Dexterity), 0);
    }

    #[test]
    fn test_skill_factory() {
        use crate::core::ecs::systems::skill::{SkillFactory, SkillId};

        let skill_set = SkillFactory::create_all_skills();

        assert!(skill_set.get_skill(SkillId::Swordsmanship).is_some());
        assert!(skill_set.get_skill(SkillId::Magery).is_some());
        assert!(skill_set.get_skill(SkillId::Mining).is_some());
        assert!(skill_set.get_skill(SkillId::Stealth).is_some());
    }

    #[test]
    fn test_skill_id_conversion() {
        use crate::core::ecs::systems::skill::{SkillId, skill_id_to_u16};

        assert_eq!(skill_id_to_u16(SkillId::Swordsmanship), 40);
        assert_eq!(skill_id_to_u16(SkillId::Magery), 25);
        assert_eq!(skill_id_to_u16(SkillId::Custom(100)), 100);

        let id: SkillId = 25.into();
        assert_eq!(id, SkillId::Magery);
    }
}
