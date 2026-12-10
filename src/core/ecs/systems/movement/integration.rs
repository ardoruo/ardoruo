use bevy_ecs::prelude::*;
use tracing::{info, warn};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::{Direction, Movement, MovementSystem};
use crate::network::movement_handler::{MoveCommand, MoveCommandQueue};

#[derive(Debug, Clone, Resource)]
pub struct MovementIntegrationConfig {
    pub max_move_distance: i32,
    pub speed_multiplier: f32,
    pub enable_path_cache: bool,
    pub path_cache_size: usize,
    pub confirmation_delay_ms: u64,
}

impl Default for MovementIntegrationConfig {
    fn default() -> Self {
        Self {
            max_move_distance: 100,
            speed_multiplier: 1.0,
            enable_path_cache: true,
            path_cache_size: 1000,
            confirmation_delay_ms: 50,
        }
    }
}

#[derive(Debug, Resource)]
pub struct MovementIntegrationState {
    pub move_queue: MoveCommandQueue,
    pub pending_confirmations: Vec<MoveConfirmation>,
    pub stats: MovementStats,
    pub config: MovementIntegrationConfig,
}

impl Default for MovementIntegrationState {
    fn default() -> Self {
        Self {
            move_queue: MoveCommandQueue::new(),
            pending_confirmations: Vec::new(),
            stats: MovementStats::default(),
            config: MovementIntegrationConfig::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MoveConfirmation {
    pub entity: Entity,
    pub direction: Direction,
    pub sequence: u8,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MovementStats {
    pub total_moves: u64,
    pub failed_moves: u64,
    pub failed_moves_rate: f32,
    pub average_path_length: f32,
    pub cache_hit_rate: f32,
}

pub struct MovementIntegrationSystem;

impl MovementIntegrationSystem {
    pub fn process_movement_commands(
        mut state: ResMut<MovementIntegrationState>,
        mut query: Query<(&Transform, &mut Movement)>,
    ) {
        let commands = state.move_queue.take_commands();
        state.stats.total_moves += commands.len() as u64;

        for command in commands {
            if let Ok((transform, mut movement)) = query.get_mut(command.entity) {
                let (dx, dy) = command.direction.offset();
                let target_x = transform.position.x as i32 + dx;
                let target_y = transform.position.y as i32 + dy;

                movement.target_x = target_x;
                movement.target_y = target_y;
                movement.is_moving = true;
                movement.direction = Some(command.direction);
                movement.path = vec![(target_x, target_y)];
                movement.path_index = 0;

                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                });

                info!(
                    "🚶 實體 {:?} 開始移動: 方向={:?}, 目標=({}, {})",
                    command.entity, command.direction, target_x, target_y
                );
            } else {
                warn!("❌ 找不到實體 {:?} 的移動組件", command.entity);
                state.stats.failed_moves += 1;
            }
        }
    }

    pub fn send_move_confirmations(
        state: ResMut<MovementIntegrationState>,
        query: Query<(Entity, &Movement)>,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        for (entity, movement) in query.iter() {
            if movement.is_moving {
                if let Some(confirmation) = state
                    .pending_confirmations
                    .iter()
                    .find(|c| c.entity == entity)
                {
                    if now - confirmation.timestamp >= state.config.confirmation_delay_ms {
                        info!(
                            "📤 發送移動確認: 實體={:?}, 方向={:?}, 序列={}",
                            entity, confirmation.direction, confirmation.sequence
                        );
                    }
                }
            }
        }
    }

    pub fn cleanup_old_confirmations(mut state: ResMut<MovementIntegrationState>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        state
            .pending_confirmations
            .retain(|c| now - c.timestamp < 1000);
    }

    pub fn update_movement_stats(
        mut state: ResMut<MovementIntegrationState>,
        query: Query<&Movement>,
    ) {
        let total_moves = state.stats.total_moves;
        if total_moves > 0 {
            state.stats.failed_moves_rate = state.stats.failed_moves as f32 / total_moves as f32;
        }

        let mut total_length = 0;
        let mut count = 0;
        for movement in query.iter() {
            total_length += movement.path.len();
            count += 1;
        }
        if count > 0 {
            state.stats.average_path_length = total_length as f32 / count as f32;
        }
    }

    pub fn add_move_command(
        state: &mut MovementIntegrationState,
        entity: Entity,
        direction: Direction,
        sequence: u8,
    ) {
        let command = MoveCommand {
            entity,
            direction,
            sequence,
        };
        state.move_queue.add_command(command);
    }

    pub fn get_stats(state: &MovementIntegrationState) -> &MovementStats {
        &state.stats
    }
}

pub struct MovementIntegrationSystems;

impl MovementIntegrationSystems {
    pub fn systems() -> impl IntoSystemConfigs {
        (
            MovementIntegrationSystem::process_movement_commands,
            MovementSystem::update_movement,
            MovementIntegrationSystem::send_move_confirmations,
            MovementIntegrationSystem::cleanup_old_confirmations,
            MovementIntegrationSystem::update_movement_stats,
        )
            .chain()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::*;

    #[test]
    fn test_movement_integration_config() {
        let config = MovementIntegrationConfig::default();
        assert_eq!(config.max_move_distance, 100);
        assert_eq!(config.speed_multiplier, 1.0);
        assert!(config.enable_path_cache);
        assert_eq!(config.path_cache_size, 1000);
        assert_eq!(config.confirmation_delay_ms, 50);
    }

    #[test]
    fn test_movement_integration_state() {
        let state = MovementIntegrationState::default();
        assert_eq!(state.move_queue.commands.len(), 0);
        assert_eq!(state.pending_confirmations.len(), 0);
        assert_eq!(state.stats.total_moves, 0);
        assert_eq!(state.stats.failed_moves, 0);
    }

    #[test]
    fn test_add_move_command() {
        let mut state = MovementIntegrationState::default();
        let entity = Entity::from_bits(1);

        MovementIntegrationSystem::add_move_command(&mut state, entity, Direction::North, 1);
        assert_eq!(state.move_queue.commands.len(), 1);

        let command = &state.move_queue.commands[0];
        assert_eq!(command.entity, entity);
        assert_eq!(command.direction, Direction::North);
        assert_eq!(command.sequence, 1);
    }

    #[test]
    fn test_move_confirmation() {
        let confirmation = MoveConfirmation {
            entity: Entity::from_bits(1),
            direction: Direction::East,
            sequence: 5,
            timestamp: 1000,
        };

        assert_eq!(confirmation.entity, Entity::from_bits(1));
        assert_eq!(confirmation.direction, Direction::East);
        assert_eq!(confirmation.sequence, 5);
        assert_eq!(confirmation.timestamp, 1000);
    }

    #[test]
    fn test_movement_stats() {
        let mut stats = MovementStats::default();
        stats.total_moves = 100;
        stats.failed_moves = 5;
        stats.average_path_length = 10.5;
        stats.cache_hit_rate = 0.85;

        assert_eq!(stats.total_moves, 100);
        assert_eq!(stats.failed_moves, 5);
        assert_eq!(stats.average_path_length, 10.5);
        assert_eq!(stats.cache_hit_rate, 0.85);
    }
}
