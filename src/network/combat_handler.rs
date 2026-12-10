//! 網絡戰鬥處理器
//!
//! 處理客戶端發送的戰鬥封包，並將其轉換為 ECS 命令。

use bevy_ecs::prelude::*;
use tracing::{info, warn};

use crate::core::ecs::systems::combat::{AttackTarget, Combatant};
use crate::core::entity_mapping::EntityMappingManager;
use crate::network::codec::UoPacket;

/// 戰鬥命令
#[derive(Debug, Clone)]
pub struct CombatCommand {
    pub attacker_entity: Entity,
    pub target_serial: u32,
    pub timestamp: std::time::Instant,
}

/// 戰鬥命令隊列
#[derive(Debug, Resource, Default)]
pub struct CombatCommandQueue {
    commands: Vec<CombatCommand>,
}

impl CombatCommandQueue {
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    pub fn add_command(&mut self, command: CombatCommand) {
        self.commands.push(command);
    }

    pub fn take_commands(&mut self) -> Vec<CombatCommand> {
        std::mem::take(&mut self.commands)
    }
}

/// 戰鬥處理器
pub struct CombatHandler;

impl CombatHandler {
    /// 處理攻擊封包
    pub fn handle_packet(
        packet: UoPacket,
        attacker_entity: Entity,
        combat_queue: &mut CombatCommandQueue,
    ) {
        match packet {
            UoPacket::Attack { target_serial } => {
                info!(
                    "⚔️ 處理攻擊封包: 攻擊者實體={:?}, 目標序列號={}",
                    attacker_entity, target_serial
                );

                // 創建戰鬥命令
                let command = CombatCommand {
                    attacker_entity,
                    target_serial,
                    timestamp: std::time::Instant::now(),
                };

                combat_queue.add_command(command);
            }
            _ => {
                // 忽略其他封包
            }
        }
    }
}

/// 戰鬥命令處理系統
pub struct CombatCommandSystem;

impl CombatCommandSystem {
    /// 處理戰鬥命令
    pub fn process_commands(
        mut combat_queue: ResMut<CombatCommandQueue>,
        entity_mapping: Res<EntityMappingManager>,
        mut commands: Commands,
    ) {
        let commands_list = combat_queue.take_commands();

        for command in commands_list {
            info!(
                "⚔️ 處理戰鬥命令: 攻擊者={:?}, 目標序列號={}",
                command.attacker_entity, command.target_serial
            );

            // 使用實體映射系統解析目標序列號
            if let Some(target_entity) = entity_mapping.get_entity(command.target_serial) {
                // 為攻擊者添加 AttackTarget 組件
                commands
                    .entity(command.attacker_entity)
                    .insert(AttackTarget {
                        target: target_entity,
                    });

                // 標記攻擊者為戰鬥狀態
                commands.entity(command.attacker_entity).insert(Combatant);

                info!(
                    "✅ 戰鬥命令處理成功: {:?} -> {:?} (序列號: {})",
                    command.attacker_entity, target_entity, command.target_serial
                );
            } else {
                warn!(
                    "⚠️ 無法解析目標序列號: {}，攻擊者: {:?}",
                    command.target_serial, command.attacker_entity
                );

                // 仍然標記攻擊者為戰鬥狀態，但沒有目標
                commands.entity(command.attacker_entity).insert(Combatant);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_combat_command_queue() {
        let mut queue = CombatCommandQueue::new();
        let entity = Entity::from_bits(1);

        let command = CombatCommand {
            attacker_entity: entity,
            target_serial: 0x12345678,
            timestamp: std::time::Instant::now(),
        };

        queue.add_command(command.clone());
        assert_eq!(queue.commands.len(), 1);

        let commands = queue.take_commands();
        assert_eq!(commands.len(), 1);
        assert_eq!(queue.commands.len(), 0);

        let retrieved = &commands[0];
        assert_eq!(retrieved.attacker_entity, entity);
        assert_eq!(retrieved.target_serial, 0x12345678);
    }
}
