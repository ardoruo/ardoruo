use bevy_ecs::prelude::*;
use std::time::Duration;

// 定義組件
#[derive(Component)]
struct CombatStats {
    hit_points: u16,
    max_hit_points: u16,
}

#[derive(Component)]
struct CombatState {
    last_attack_time: Duration,
}

#[derive(Component)]
struct AttackTarget {
    target: Entity,
}

#[derive(Component)]
struct Combatant;

// 衝突的系統 1
fn combat_attack_system(
    mut attackers: Query<(&mut CombatState, &AttackTarget), With<Combatant>>,
    mut defenders: Query<&mut CombatStats, With<Combatant>>,
) {
    for (mut combat_state, attack_target) in attackers.iter_mut() {
        // 模擬攻擊邏輯
        combat_state.last_attack_time = Duration::from_secs(0);

        if let Ok(mut defender_stats) = defenders.get_mut(attack_target.target) {
            defender_stats.hit_points = defender_stats.hit_points.saturating_sub(10);
        }
    }
}

// 衝突的系統 2
fn regeneration_system(mut combatants: Query<&mut CombatStats>) {
    for mut stats in combatants.iter_mut() {
        if stats.hit_points < stats.max_hit_points {
            stats.hit_points = stats.hit_points.saturating_add(1);
        }
    }
}

fn main() {
    // 創建世界和調度器
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 創建測試實體
    let entity1 = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
            },
            CombatState {
                last_attack_time: Duration::from_secs(0),
            },
            AttackTarget {
                target: Entity::from_bits(1),
            },
            Combatant,
        ))
        .id();

    let entity2 = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
            },
            Combatant,
        ))
        .id();

    // 設置攻擊目標
    if let Ok(mut entity) = world.get_entity_mut(entity1) {
        entity.get_mut::<AttackTarget>().unwrap().target = entity2;
    }

    // 添加系統 - 這應該會導致 B0001 錯誤
    schedule.add_systems((combat_attack_system, regeneration_system));

    println!("🧪 測試 ECS 衝突...");

    // 運行調度器
    schedule.run(&mut world);

    println!("✅ 測試完成（如果沒有崩潰，則可能沒有檢測到衝突）");
}
