use bevy_ecs::prelude::*;
use tracing::{info, warn};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::main::{
    Direction, Movement, MovementSystem as CoreMovementSystem,
};
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::network::movement_handler::{MoveCommand, MoveCommandQueue};

#[derive(Debug, Resource)]
pub struct IntegratedMovementSystem {
    command_queue: MoveCommandQueue,
    stats: MovementStats,
}

#[derive(Debug, Clone)]
pub struct MovementStats {
    pub total_moves: u64,
    pub successful_moves: u64,
    pub failed_moves: u64,
    pub average_path_length: f32,
}

impl Default for MovementStats {
    fn default() -> Self {
        Self {
            total_moves: 0,
            successful_moves: 0,
            failed_moves: 0,
            average_path_length: 0.0,
        }
    }
}

impl IntegratedMovementSystem {
    pub fn new() -> Self {
        Self {
            command_queue: MoveCommandQueue::new(),
            stats: MovementStats::default(),
        }
    }

    pub fn process_move_command(
        &mut self,
        command: MoveCommand,
        transform: &Transform,
        movement: &mut Movement,
    ) -> bool {
        self.stats.total_moves += 1;

        let (dx, dy) = command.direction.offset();
        let target_x = transform.position.x as i32 + dx;
        let target_y = transform.position.y as i32 + dy;

        movement.target_x = target_x;
        movement.target_y = target_y;
        movement.is_moving = true;
        movement.direction = Some(command.direction);
        movement.path = vec![(target_x, target_y)];
        movement.path_index = 0;

        self.stats.successful_moves += 1;
        self.stats.average_path_length =
            (self.stats.average_path_length * (self.stats.successful_moves as f32 - 1.0) + 1.0)
                / self.stats.successful_moves as f32;

        true
    }

    pub fn process_commands(&mut self, mut query: Query<(&Transform, &mut Movement)>) -> usize {
        let commands = self.command_queue.take_commands();
        let mut processed = 0;

        for command in commands {
            if let Ok((transform, mut movement)) = query.get_mut(command.entity) {
                if self.process_move_command(command, transform, &mut movement) {
                    processed += 1;
                }
            } else {
                warn!("找不到實體 {:?} 的移動組件", command.entity);
                self.stats.failed_moves += 1;
            }
        }

        processed
    }

    pub fn add_command(&mut self, command: MoveCommand) {
        self.command_queue.add_command(command);
    }

    pub fn get_stats(&self) -> &MovementStats {
        &self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = MovementStats::default();
    }
}

pub struct IntegratedMovementSystemPlugin;

impl IntegratedMovementSystemPlugin {
    pub fn process_commands_system(
        mut movement_system: ResMut<IntegratedMovementSystem>,
        query: Query<(&Transform, &mut Movement)>,
    ) {
        let processed = movement_system.process_commands(query);

        if processed > 0 {
            info!("處理了 {} 個移動命令", processed);
        }
    }

    pub fn update_stats_system(movement_system: Res<IntegratedMovementSystem>) {
        let stats = movement_system.get_stats();

        if stats.total_moves > 0 {
            let success_rate = (stats.successful_moves as f32 / stats.total_moves as f32) * 100.0;
            info!(
                "移動統計: 總移動={}, 成功={} ({:.1}%), 失敗={}, 平均路徑長度={:.1}",
                stats.total_moves,
                stats.successful_moves,
                success_rate,
                stats.failed_moves,
                stats.average_path_length
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::*;

    #[test]
    fn test_integrated_movement_system() {
        let mut system = IntegratedMovementSystem::new();
        let entity = Entity::from_bits(1);

        let command = MoveCommand {
            entity,
            direction: Direction::North,
            sequence: 1,
        };

        system.add_command(command.clone());

        let mut world = World::new();
        world.insert_resource(system);

        let entity_id = world
            .spawn((
                Transform {
                    position: glam::Vec3::new(10.0, 10.0, 0.0),
                    facing: 0,
                    ..Default::default()
                },
                Movement::new(10, 10, 2.0),
            ))
            .id();

        let mut system = world.resource_mut::<IntegratedMovementSystem>();
        let mut query = world.query::<(&Transform, &mut Movement)>();

        let processed = system.process_commands(query);
        assert_eq!(processed, 1);

        let stats = system.get_stats();
        assert_eq!(stats.total_moves, 1);
        assert_eq!(stats.successful_moves, 1);
        assert_eq!(stats.failed_moves, 0);
    }

    #[test]
    fn test_movement_stats() {
        let mut system = IntegratedMovementSystem::new();
        let entity = Entity::from_bits(1);

        for i in 0..5 {
            let command = MoveCommand {
                entity,
                direction: Direction::East,
                sequence: i,
            };
            system.add_command(command);
        }

        system.reset_stats();
        let stats = system.get_stats();
        assert_eq!(stats.total_moves, 0);
        assert_eq!(stats.successful_moves, 0);
        assert_eq!(stats.failed_moves, 0);
    }
}
