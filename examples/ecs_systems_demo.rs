//! ECS 系統完整演示
//!
//! 展示 ArdorUO 的所有 ECS 系統：背包、物品、戰鬥、技能、AI、感知

use ardor_uo::core::ecs::components::{Mobile, Player, Transform};
use ardor_uo::core::ecs::events::PerceptionType;
use ardor_uo::core::ecs::systems::{
    ai::{AIContext, AIController, AIType, Behavior, HomePosition, UtilityAI},
    combat::{CombatState, CombatStats, Combatant},
    inventory::{EquipSlot, Equipment, Inventory, ItemWeight},
    item::{
        ArmorSlot, ArmorStats, ArmorType, Durability, Equippable, ItemData, ItemRarity, ItemType,
        StatBonuses, WeaponStats, WeaponType,
    },
    sensing::{AlertState, Detectable, Memory, MemoryEntry, Perception, ThreatLevel},
    skill::{ActiveBuffs, Skill, SkillCooldowns, SkillId, SkillLockState, SkillSet},
};
use ardor_uo::core::ecs::world::GameWorld;
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::time::Instant;

fn main() {
    println!("=== ArdorUO ECS 系統完整演示 ===\n");

    let mut world = World::new();
    world.insert_resource(GameWorld::new("Demo World", 1));

    // ========================================
    // 1. 創建玩家實體
    // ========================================
    println!("【1. 創建玩家實體】");

    let player = world
        .spawn((
            Transform::new(Vec3::new(1000.0, 2000.0, 0.0), 0, 0),
            Mobile::default(),
            Player::new("test_account", "Demo Hero", 1001),
            CombatStats {
                strength: 50,
                dexterity: 40,
                intelligence: 30,
                hit_points: 100,
                max_hit_points: 100,
                mana: 50,
                max_mana: 50,
                stamina: 100,
                max_stamina: 100,
                ..Default::default()
            },
            CombatState::default(),
            Combatant,
            Inventory::new(125, 400),
            Equipment::default(),
            SkillSet::default(),
            SkillCooldowns::default(),
            ActiveBuffs::default(),
            Detectable::default(),
        ))
        .id();

    println!("   玩家實體創建完成: {:?}", player);

    // ========================================
    // 2. 背包系統演示
    // ========================================
    println!("\n【2. 背包系統演示】");

    let sword = world
        .spawn((
            ItemData {
                item_id: 0x0F5E,
                name: "Katana".to_string(),
                description: "A sharp Japanese sword".to_string(),
                base_value: 500,
                item_type: ItemType::Weapon,
                rarity: ItemRarity::Uncommon,
                level_requirement: 10,
            },
            WeaponStats {
                min_damage: 10,
                max_damage: 15,
                attack_speed: 1.2,
                weapon_type: WeaponType::Sword,
                range: 1,
                damage_bonus: 0,
                hit_chance_bonus: 0,
            },
            ItemWeight(5),
            Durability::new(100),
            Equippable {
                slot: EquipSlot::MainHand,
                stat_bonuses: StatBonuses::default(),
            },
        ))
        .id();

    println!("   創建武器: Katana ({:?})", sword);

    let armor = world
        .spawn((
            ItemData {
                item_id: 0x1415,
                name: "Plate Armor".to_string(),
                description: "Heavy plate armor".to_string(),
                base_value: 1000,
                item_type: ItemType::Armor,
                rarity: ItemRarity::Rare,
                level_requirement: 20,
            },
            ArmorStats {
                physical_resistance: 30,
                magical_resistance: 10,
                armor_type: ArmorType::Plate,
                slot: ArmorSlot::Chest,
            },
            ItemWeight(20),
            Durability::new(150),
            Equippable {
                slot: EquipSlot::Chest,
                stat_bonuses: StatBonuses::default(),
            },
        ))
        .id();

    println!("   創建護甲: Plate Armor ({:?})", armor);

    {
        let mut inventory = world.get_mut::<Inventory>(player).unwrap();
        inventory.add_item(sword, 5);
        inventory.add_item(armor, 20);
        inventory.add_gold(1000);

        println!(
            "   背包狀態: {}/{} 槽位, {}/{} 重量, {} 金幣",
            inventory.item_count(),
            inventory.max_slots,
            inventory.current_weight,
            inventory.max_weight,
            inventory.gold
        );
    }

    {
        let mut equipment = world.get_mut::<Equipment>(player).unwrap();
        equipment.equip(EquipSlot::MainHand, sword);
        equipment.equip(EquipSlot::Chest, armor);

        println!(
            "   已裝備: 主手={:?}, 胸甲={:?}",
            equipment.get_equipped(EquipSlot::MainHand),
            equipment.get_equipped(EquipSlot::Chest)
        );
    }

    // ========================================
    // 3. 技能系統演示
    // ========================================
    println!("\n【3. 技能系統演示】");

    {
        let mut skill_set = world.get_mut::<SkillSet>(player).unwrap();

        skill_set.add_skill(Skill {
            id: SkillId::Swordsmanship,
            name: "Swordsmanship".to_string(),
            value: 80.0,
            cap: 100.0,
            lock_state: SkillLockState::Up,
        });

        skill_set.add_skill(Skill {
            id: SkillId::Tactics,
            name: "Tactics".to_string(),
            value: 75.0,
            cap: 100.0,
            lock_state: SkillLockState::Up,
        });

        skill_set.add_skill(Skill {
            id: SkillId::Healing,
            name: "Healing".to_string(),
            value: 50.0,
            cap: 100.0,
            lock_state: SkillLockState::Up,
        });

        println!("   技能列表:");
        for skill in skill_set.skills.values() {
            println!(
                "     - {} : {:.1}/{:.1} ({:?})",
                skill.name, skill.value, skill.cap, skill.lock_state
            );
        }

        println!("   總技能點數: {:.1}", skill_set.total_skill_points());

        if let Some(skill) = skill_set.get_skill_mut(SkillId::Swordsmanship) {
            let old_value = skill.value;
            skill.gain(0.5);
            println!(
                "   Swordsmanship 技能增長: {:.1} -> {:.1}",
                old_value, skill.value
            );
        }
    }

    // ========================================
    // 4. 戰鬥系統演示
    // ========================================
    println!("\n【4. 戰鬥系統演示】");

    let enemy = world
        .spawn((
            Transform::new(Vec3::new(1005.0, 2000.0, 0.0), 0, 0),
            Mobile::default(),
            CombatStats {
                strength: 30,
                dexterity: 25,
                intelligence: 10,
                hit_points: 80,
                max_hit_points: 80,
                mana: 0,
                max_mana: 0,
                stamina: 50,
                max_stamina: 50,
                ..Default::default()
            },
            CombatState::default(),
            Combatant,
            AIController {
                ai_type: AIType::Aggressive,
                current_behavior: Behavior::Idle,
                behavior_cooldown: 0.0,
                last_decision_time: 0.0,
            },
            UtilityAI::default(),
            HomePosition {
                position: (1005.0, 2000.0),
                map_id: 0,
                wander_radius: 50.0,
            },
            Perception::default(),
            Memory::default(),
            AlertState::default(),
            Detectable::default(),
        ))
        .id();

    println!("   創建敵人 NPC: {:?}", enemy);

    {
        let mut player_combat = world.get_mut::<CombatState>(player).unwrap();
        player_combat.start_combat(enemy);
        println!("   玩家進入戰鬥狀態，目標: {:?}", enemy);
    }

    {
        let player_stats = world.get::<CombatStats>(player).unwrap();
        let weapon_stats = world.get::<WeaponStats>(sword).unwrap();

        let base_damage = (weapon_stats.min_damage + weapon_stats.max_damage) / 2;
        let str_bonus = player_stats.strength / 10;
        let total_damage = base_damage + str_bonus;

        println!(
            "   傷害計算: 基礎傷害={}, 力量加成={}, 總傷害={}",
            base_damage, str_bonus, total_damage
        );

        let mut enemy_stats = world.get_mut::<CombatStats>(enemy).unwrap();
        let old_hp = enemy_stats.hit_points;
        enemy_stats.take_damage(total_damage);
        println!(
            "   敵人受到傷害: {} -> {} HP",
            old_hp, enemy_stats.hit_points
        );
        println!("   敵人存活: {}", enemy_stats.is_alive());
    }

    // ========================================
    // 5. AI 系統演示
    // ========================================
    println!("\n【5. AI 系統演示】");

    {
        let enemy_stats = world.get::<CombatStats>(enemy).unwrap();
        let enemy_transform = world.get::<Transform>(enemy).unwrap();
        let player_transform = world.get::<Transform>(player).unwrap();

        let distance = (enemy_transform.position - player_transform.position).length();
        let context = AIContext {
            health_percent: enemy_stats.health_percent(),
            stamina_percent: enemy_stats.stamina as f32 / enemy_stats.max_stamina as f32,
            mana_percent: 0.0,
            target_distance: Some(distance),
            distance_to_home: 0.0,
            target_health_percent: Some(1.0),
            threat_level: ThreatLevel::High,
            enemy_count: 1,
            alert_state: AlertState::Combat,
        };

        println!("   AI 上下文:");
        println!("     - 血量百分比: {:.1}%", context.health_percent * 100.0);
        println!(
            "     - 與目標距離: {:.1}",
            context.target_distance.unwrap_or(0.0)
        );
        println!("     - 威脅等級: {:?}", context.threat_level);

        let mut ai = world.get_mut::<UtilityAI>(enemy).unwrap();
        let best_behavior = ai.evaluate(&context);

        println!("   行為評分:");
        for (behavior, score) in &ai.action_scores {
            println!("     - {:?}: {:.3}", behavior, score);
        }

        println!("   選擇行為: {:?}", best_behavior);

        let mut controller = world.get_mut::<AIController>(enemy).unwrap();
        controller.current_behavior = best_behavior;
    }

    // ========================================
    // 6. 感知系統演示
    // ========================================
    println!("\n【6. 感知系統演示】");

    let (player_pos, enemy_pos, sight_range, hearing_range, close_range) = {
        let perception = world.get::<Perception>(enemy).unwrap();
        let player_transform = world.get::<Transform>(player).unwrap();
        let enemy_transform = world.get::<Transform>(enemy).unwrap();
        (
            player_transform.position,
            enemy_transform.position,
            perception.sight_range,
            perception.hearing_range,
            perception.close_range,
        )
    };

    let distance = (player_pos - enemy_pos).length();

    println!("   感知範圍:");
    println!("     - 視線範圍: {}", sight_range);
    println!("     - 聽覺範圍: {}", hearing_range);
    println!("     - 近距離範圍: {}", close_range);

    let in_sight = distance <= sight_range;
    let in_hearing = distance <= hearing_range;
    let in_close = distance <= close_range;

    println!("   玩家距離: {:.1}", distance);
    println!(
        "   感知結果: 視線={}, 聽覺={}, 近距離={}",
        in_sight, in_hearing, in_close
    );

    if in_sight {
        let mut memory = world.get_mut::<Memory>(enemy).unwrap();
        let entry = MemoryEntry {
            entity: player,
            last_known_position: (player_pos.x, player_pos.y),
            last_seen: Instant::now(),
            threat_level: ThreatLevel::High,
            perception_type: PerceptionType::Sight,
        };
        memory.remember(entry);
        println!("   已將玩家加入記憶");
    }

    {
        let memory = world.get::<Memory>(enemy).unwrap();
        if let Some(entry) = memory.get(player) {
            println!("   記憶中的玩家:");
            println!("     - 最後位置: {:?}", entry.last_known_position);
            println!("     - 威脅等級: {:?}", entry.threat_level);
        }
    }

    // ========================================
    // 7. 統計資訊
    // ========================================
    println!("\n【7. 世界統計】");

    let total_entities = world.entities().len();
    let player_count = world.query::<&Player>().iter(&world).count();
    let item_count = world.query::<&ItemData>().iter(&world).count();
    let combatant_count = world.query::<&Combatant>().iter(&world).count();
    let ai_count = world.query::<&AIController>().iter(&world).count();

    println!("   總實體數: {}", total_entities);
    println!("   玩家數量: {}", player_count);
    println!("   物品數量: {}", item_count);
    println!("   戰鬥單位: {}", combatant_count);
    println!("   AI 單位: {}", ai_count);

    if let Some(game_world) = world.get_resource::<GameWorld>() {
        println!("   世界名稱: {}", game_world.name);
        println!("   運行時間: {:?}", game_world.uptime());
    }

    println!("\n=== 演示完成 ===");
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_ecs_systems_demo_compiles() {
        assert!(true);
    }
}
