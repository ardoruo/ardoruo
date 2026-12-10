use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::systems::combat::{CombatState, CombatStats};
use ardor_uo::core::ecs::systems::combat_extended::{ExtendedCombatSystem, PvPStats};
use ardor_uo::core::ecs::systems::combat_integrated::{
    CombatConfig, IntegratedCombatStats, IntegratedCombatSystem,
};
use ardor_uo::core::ecs::systems::item::{ArmorStats, WeaponStats, WeaponType};
use ardor_uo::core::ecs::systems::movement::{Direction, Movement, MovementSystem};
use ardor_uo::core::ecs::systems::skill_extended::{ExtendedSkill, SkillId, SkillSet};
use ardor_uo::network::movement_handler::{MoveCommand, MoveCommandQueue};
use bevy_ecs::prelude::*;
use std::time::Duration;

fn main() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    println!("🎮 遊戲邏輯整合測試開始...");

    test_movement_system(&mut world);
    test_combat_system(&mut world);
    test_skill_system(&mut world);
    test_integrated_systems(&mut world);

    println!("✅ 所有遊戲邏輯整合測試完成！");
}

fn test_movement_system(world: &mut World) {
    println!("🚶 測試移動系統...");

    let entity = world
        .spawn((Transform::default(), Movement::new(0, 0, 2.0)))
        .id();

    let mut move_queue = MoveCommandQueue::new();
    let command = MoveCommand {
        entity,
        direction: Direction::North,
        sequence: 1,
    };
    move_queue.add_command(command);

    world.insert_resource(move_queue);

    let mut query = world.query::<(&Transform, &mut Movement)>();
    for (transform, mut movement) in query.iter_mut(world) {
        movement.target_x = 0;
        movement.target_y = -1;
        movement.is_moving = true;
        movement.direction = Some(Direction::North);
        movement.path = vec![(0, -1)];
        movement.path_index = 0;
    }

    println!("✅ 移動系統測試完成");
}

fn test_combat_system(world: &mut World) {
    println!("⚔️ 測試戰鬥系統...");

    let attacker = world
        .spawn((
            Player::default(),
            IntegratedCombatStats::new_player(),
            CombatState::default(),
            Transform::default(),
        ))
        .id();

    let target = world
        .spawn((
            Player::default(),
            IntegratedCombatStats::new_player(),
            CombatState::default(),
            Transform::default(),
        ))
        .id();

    let mut attacker_query = world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();
    let mut target_query = world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();
    let config = CombatConfig::default();

    let can_attack = IntegratedCombatSystem::can_attack(
        &world,
        attacker,
        target,
        &mut attacker_query,
        &mut target_query,
        &config,
    );

    println!("🤔 是否可以攻擊: {}", can_attack);

    let mut attacker_stats = world.entity_mut(attacker);
    let mut target_stats = world.entity_mut(target);

    let attacker_combat_stats = attacker_stats.get_mut::<IntegratedCombatStats>().unwrap();
    let target_combat_stats = target_stats.get_mut::<IntegratedCombatStats>().unwrap();

    attacker_combat_stats.enable_pvp();
    target_combat_stats.enable_pvp();

    println!(
        "🎯 攻擊者 PvP 狀態: {}",
        attacker_combat_stats.pvp_stats.is_pvp_enabled
    );
    println!(
        "🎯 目標 PvP 狀態: {}",
        target_combat_stats.pvp_stats.is_pvp_enabled
    );

    let weapon_stats = WeaponStats {
        min_damage: 10,
        max_damage: 20,
        attack_speed: 1.0,
        weapon_type: WeaponType::Sword,
        range: 1,
    };

    let damage = ExtendedCombatSystem::calculate_pvp_damage(
        &attacker_combat_stats.base_stats,
        &target_combat_stats.base_stats,
        Some(&weapon_stats),
        None,
        None,
        2.0,
    );

    println!("💥 計算傷害: {}", damage);

    println!("✅ 戰鬥系統測試完成");
}

fn test_skill_system(world: &mut World) {
    println!("🎯 測試技能系統...");

    let mut skill_set = SkillSet::default();

    let sword_skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0);
    let archery_skill = ExtendedSkill::new(SkillId::Archery, "箭術", 25.0, 100.0);
    let magic_skill = ExtendedSkill::new(SkillId::Magery, "魔法", 20.0, 100.0);

    skill_set.add_skill(sword_skill);
    skill_set.add_skill(archery_skill);
    skill_set.add_skill(magic_skill);

    println!("📊 技能數量: {}", skill_set.skills.len());

    let leveled_up = skill_set.add_experience(SkillId::Swordsmanship, 150);
    println!("📈 劍術是否升級: {}", leveled_up);

    if let Some(skill) = skill_set.get_skill(SkillId::Swordsmanship) {
        println!("🎯 劍術等級: {}", skill.mastery_level);
        println!("🎯 劍術經驗: {}", skill.experience);
        println!("🎯 劍術數值: {}", skill.base.value);
    }

    let activated = skill_set.activate_skill(SkillId::Swordsmanship);
    println!("🔧 激活劍術: {}", activated);
    println!("🎯 激活技能數量: {}", skill_set.active_skills.len());

    println!("✅ 技能系統測試完成");
}

fn test_integrated_systems(world: &mut World) {
    println!("🔄 測試整合系統...");

    let player = world
        .spawn((
            Player::default(),
            Transform::default(),
            Movement::new(0, 0, 2.0),
            IntegratedCombatStats::new_player(),
            CombatState::default(),
        ))
        .id();

    let mut player_entity = world.entity_mut(player);

    let transform = player_entity.get::<Transform>().unwrap();
    let movement = player_entity.get::<Movement>().unwrap();
    let combat_stats = player_entity.get::<IntegratedCombatStats>().unwrap();
    let combat_state = player_entity.get::<CombatState>().unwrap();

    println!(
        "👤 玩家位置: ({}, {})",
        transform.position.x, transform.position.y
    );
    println!("🚶 移動狀態: {}", movement.is_moving);
    println!(
        "❤️ 生命值: {}/{}",
        combat_stats.base_stats.hit_points, combat_stats.base_stats.max_hit_points
    );
    println!("⚔️ 戰鬥狀態: {}", combat_state.in_combat);

    let mut skill_set = SkillSet::default();
    let sword_skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 50.0, 100.0);
    skill_set.add_skill(sword_skill);
    skill_set.activate_skill(SkillId::Swordsmanship);

    player_entity.insert(skill_set);

    println!("🎯 玩家技能配置完成");

    let mut move_queue = MoveCommandQueue::new();
    let command = MoveCommand {
        entity: player,
        direction: Direction::East,
        sequence: 2,
    };
    move_queue.add_command(command);
    world.insert_resource(move_queue);

    println!("📤 移動命令已發送");

    println!("✅ 整合系統測試完成");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_game_logic_integration() {
        let mut world = World::new();

        test_movement_system(&mut world);
        test_combat_system(&mut world);
        test_skill_system(&mut world);
        test_integrated_systems(&mut world);
    }
}
