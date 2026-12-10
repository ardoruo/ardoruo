//!
//! 處理客戶端發送的戰鬥封包，並將其轉換為 ECS 命令。

use tracing::info;

use crate::core::ecs::systems::combat::AttackTarget;
use crate::network::codec::UoPacket;

/// 攻擊命令
#[derive(Debug, Clone)]
pub struct AttackCommand {
    pub attacker: Entity,
    pub target: Entity,
    pub attack_type: AttackType,
}

/// 攻擊類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttackType {
    Physical,
    Magical,
    Fire,
    Cold,
    Poison,
    Energy,
}

/// 攻擊命令隊列
#[derive(Debug, Resource, Default)]
pub struct AttackCommandQueue {
    commands: Vec<AttackCommand>,
}

impl AttackCommandQueue {
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    pub fn add_command(&mut self, command: AttackCommand) {
        self.commands.push(command);
    }

    pub fn take_commands(&mut self) -> Vec<AttackCommand> {
        std::mem::take(&mut self.commands)
    }
}

/// 戰鬥處理器
pub struct CombatHandler;

impl CombatHandler {
    /// 處理攻擊封包
    pub fn handle_packet(packet: UoPacket, entity: Entity, attack_queue: &mut AttackCommandQueue) {
        match packet {
            UoPacket::Attack { target_serial } => {
                info!(
                    "⚔️ 處理攻擊封包: 攻擊者 {:?}, 目標 {:?}",
                    entity, target_serial
                );

                // 將目標序列號轉換為實體
                // 注意：在實際實現中，需要從序列號到實體的映射
                let target_entity = Entity::from_bits(target_serial as u64);

                attack_queue.add_command(AttackCommand {
                    attacker: entity,
                    target: target_entity,
                    attack_type: AttackType::Physical, // 默認為物理攻擊
                });
            }
            _ => {
                // 忽略其他封包類型
            }
        }
    }
}

/// 攻擊命令處理系統
pub fn attack_command_system(mut attack_queue: ResMut<AttackCommandQueue>, mut commands: Commands) {
    let attack_commands = attack_queue.take_commands();

    for command in attack_commands {
        info!(
            "⚔️ 執行攻擊命令: {:?} -> {:?}",
            command.attacker, command.target
        );

        // 為攻擊者添加 AttackTarget 組件
        commands.entity(command.attacker).insert(AttackTarget {
            target: command.target,
            last_attack_time: 0,
        });
    }
}

/// 清理過期的攻擊目標
pub fn cleanup_attack_targets_system(mut query: Query<&mut AttackTarget>) {
    for mut attack_target in query.iter_mut() {
        // 簡單實現：如果目標無效或攻擊超時，清除攻擊目標
        // 在實際實現中，需要檢查目標是否仍然有效（存在、活著、在範圍內等）
        attack_target.last_attack_time += 1;

        // 假設攻擊超時時間為 100 個遊戲幀
        if attack_target.last_attack_time > 100 {
            // 需要從實體中移除 AttackTarget 組件
            // 這需要在系統外部處理，或者使用不同的方法
        }
    }
}
