//! 網絡移動處理器
//!
//! 處理客戶端發送的移動封包，並將其轉換為 ECS 命令。

use bevy_ecs::prelude::*;
use tracing::{info, warn};

use crate::core::ecs::components::{
    Item, Mobile, Player, Tag, Transform, VendorBuyItem, VendorShopContainer, VendorShopContainers,
    VendorShopSyncState,
};
use crate::core::ecs::systems::movement::manager::{MovementManager, MovementManagerState};
use crate::core::ecs::systems::movement::{Direction, Movement};
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::npc::FunctionalNpc;
use crate::core::ecs::systems::spawner::SpawnedNpc;
use crate::core::entity_mapping::NetworkSerial;
use crate::core::item_network::PlayerEquipment;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink, UoAppearance};
use crate::network::codec::UoPacket;

/// 移動命令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveCommand {
    pub entity: Entity,
    pub session_id: Option<SessionId>,
    pub player_serial: u32,
    pub direction: Direction,
    pub raw_direction: u8,
    pub is_running: bool,
    pub sequence: u8,
}

impl MoveCommand {
    /// 建立一般移動命令（非網路來源或單元測試使用）
    pub fn new(entity: Entity, direction: Direction, sequence: u8) -> Self {
        Self {
            entity,
            session_id: None,
            player_serial: 0,
            direction,
            raw_direction: direction.to_angle(),
            is_running: false,
            sequence,
        }
    }

    /// 從網路 `0x02 PlayerMove` 封包參數建立移動命令（保留 `0x80` 奔跑位元）
    pub fn from_network(
        entity: Entity,
        session_id: SessionId,
        player_serial: u32,
        raw_direction: u8,
        sequence: u8,
    ) -> Self {
        let (direction, is_running) = MovementHandler::decode_direction(raw_direction);
        Self {
            entity,
            session_id: Some(session_id),
            player_serial,
            direction,
            raw_direction,
            is_running,
            sequence,
        }
    }
}

/// 移動命令隊列
#[derive(Debug, Resource, Default)]
pub struct MoveCommandQueue {
    commands: Vec<MoveCommand>,
}

impl MoveCommandQueue {
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    pub fn add_command(&mut self, command: MoveCommand) {
        self.commands.push(command);
    }

    pub fn take_commands(&mut self) -> Vec<MoveCommand> {
        std::mem::take(&mut self.commands)
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// 清除指定會話尚未處理的移動命令，避免重登或進場時殘留舊序列請求
    pub fn clear_session(&mut self, session_id: SessionId) {
        self.commands
            .retain(|cmd| cmd.session_id != Some(session_id));
    }
}

/// 移動處理器
pub struct MovementHandler;

impl MovementHandler {
    /// 解析 UO `0x02` 方向位元組：低 3 位元為 8 方位，最高位元 `0x80` 代表奔跑
    pub fn decode_direction(raw_direction: u8) -> (Direction, bool) {
        let is_running = (raw_direction & 0x80) != 0;
        let direction = Direction::from_angle(raw_direction & 0x07);
        (direction, is_running)
    }

    /// 處理移動封包
    pub fn handle_packet(packet: UoPacket, entity: Entity, move_queue: &mut MoveCommandQueue) {
        match packet {
            UoPacket::PlayerMove {
                direction,
                sequence,
            } => {
                let (system_direction, is_running) = Self::decode_direction(direction);
                info!(
                    "🎮 處理玩家移動: 實體={:?}, 原始方向=0x{:02X}, 系統方向={:?}, 奔跑={}, 序列={}",
                    entity, direction, system_direction, is_running, sequence
                );

                let command = MoveCommand {
                    entity,
                    session_id: None,
                    player_serial: 0,
                    direction: system_direction,
                    raw_direction: direction,
                    is_running,
                    sequence,
                };

                move_queue.add_command(command);
            }
            _ => {
                // 忽略其他封包
            }
        }
    }
}

/// 移動命令處理系統
pub struct MoveCommandSystem;

impl MoveCommandSystem {
    /// 處理移動命令
    pub fn process_commands(
        mut move_queue: ResMut<MoveCommandQueue>,
        mut query: Query<(&Transform, &mut Movement)>,
    ) {
        let commands = move_queue.take_commands();

        for command in commands {
            if let Ok((transform, mut movement)) = query.get_mut(command.entity) {
                // 計算目標位置
                let (dx, dy) = command.direction.offset();
                let target_x = transform.position.x as i32 + dx;
                let target_y = transform.position.y as i32 + dy;

                // 設置移動目標
                movement.target_x = target_x;
                movement.target_y = target_y;
                movement.is_moving = true;
                movement.direction = Some(command.direction);

                // 設置簡單路徑（直接移動到目標）
                movement.path = vec![(target_x, target_y)];
                movement.path_index = 0;

                info!(
                    "🚶 實體 {:?} 開始移動: 方向={:?}, 目標=({}, {})",
                    command.entity, command.direction, target_x, target_y
                );
            } else {
                warn!("❌ 找不到實體 {:?} 的移動組件", command.entity);
            }
        }
    }
}

/// 移動確認系統
pub struct MoveConfirmationSystem;

impl MoveConfirmationSystem {
    /// 透過 [`EcsNetworkBridge`] 發送移動確認（`0x22`）／拒絕回彈（`0x21`）與周圍視野同步封包
    pub fn send_confirmations(
        commands: Commands,
        state: ResMut<MovementManagerState>,
        bridge: Option<ResMut<EcsNetworkBridge>>,
        world_statics: Option<Res<crate::core::world_deco_loader::WorldStaticsIndex>>,
        players: Query<
            (
                Entity,
                &Transform,
                &SessionLink,
                &mut UoAppearance,
                Option<&mut Mobile>,
                &Player,
                Option<&mut VendorShopSyncState>,
            ),
            With<Player>,
        >,
        npcs: Query<
            (
                Entity,
                &Transform,
                &NetworkSerial,
                &Mobile,
                Option<&UoAppearance>,
                Option<&PlayerEquipment>,
                Option<&Tag>,
                Option<&FunctionalNpc>,
                Option<&SpawnedNpc>,
                Option<&VendorShopContainers>,
            ),
            (With<Mobile>, Without<Player>),
        >,
        equipped_items: Query<(&Item, &NetworkSerial)>,
        shop_containers: Query<
            (&Container, &Item, &NetworkSerial, &VendorShopContainer),
        >,
        shop_items: Query<
            (
                &Item,
                &NetworkSerial,
                &VendorBuyItem,
                Option<&crate::core::item_network::ContainerPosition>,
            ),
        >,
        ground_items: Query<(
            &Transform,
            &Item,
            &NetworkSerial,
            &crate::core::item_network::ItemLocation,
        )>,
    ) {
        MovementManager::send_move_confirmations(
            commands,
            state,
            bridge,
            world_statics,
            players,
            npcs,
            equipped_items,
            shop_containers,
            shop_items,
            ground_items,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_move_command_queue() {
        let mut queue = MoveCommandQueue::new();
        let entity = Entity::from_bits(1);

        let command = MoveCommand::new(entity, Direction::North, 1);

        queue.add_command(command);
        assert_eq!(queue.len(), 1);
        assert!(!queue.is_empty());

        let commands = queue.take_commands();
        assert_eq!(commands.len(), 1);
        assert!(queue.is_empty());

        let retrieved = &commands[0];
        assert_eq!(retrieved.entity, entity);
        assert_eq!(retrieved.direction, Direction::North);
        assert_eq!(retrieved.sequence, 1);
        assert!(!retrieved.is_running);
    }

    #[test]
    fn test_direction_conversion_and_running_flag() {
        let test_cases = vec![
            (0, Direction::North),
            (1, Direction::Northeast),
            (2, Direction::East),
            (3, Direction::Southeast),
            (4, Direction::South),
            (5, Direction::Southwest),
            (6, Direction::West),
            (7, Direction::Northwest),
        ];

        for (uo_dir, expected) in test_cases {
            let (walk_dir, walk_running) = MovementHandler::decode_direction(uo_dir);
            assert_eq!(walk_dir, expected, "步行 UO 方向 {} 轉換失敗", uo_dir);
            assert!(!walk_running);

            let (run_dir, run_running) = MovementHandler::decode_direction(uo_dir | 0x80);
            assert_eq!(run_dir, expected, "奔跑 UO 方向 {} 轉換失敗", uo_dir);
            assert!(run_running);
        }

        let cmd = MoveCommand::from_network(Entity::from_bits(7), SessionId(3), 42, 0x83, 9);
        assert_eq!(cmd.session_id, Some(SessionId(3)));
        assert_eq!(cmd.player_serial, 42);
        assert_eq!(cmd.direction, Direction::Southeast);
        assert_eq!(cmd.raw_direction, 0x83);
        assert!(cmd.is_running);
        assert_eq!(cmd.sequence, 9);
    }
}
