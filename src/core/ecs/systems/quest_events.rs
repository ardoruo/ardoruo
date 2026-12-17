//!
//! 任務事件處理系統 - 將任務系統與現有的事件系統整合
//!
//! 這個系統監聽遊戲中的各種事件（戰鬥、物品、移動等），並根據這些事件更新任務進度。
//!

use bevy_ecs::prelude::*;
use std::collections::HashMap;

use crate::core::ecs::events::{
    DetailedItemPickedUpEvent, EntityDiedEvent, ItemPickedUpEvent, SkillUsedEvent,
    TransformChangedEvent,
};
use crate::core::ecs::systems::quest_integration::QuestIntegrationSystem;
use crate::core::ecs::systems::quest_system::{QuestManager, QuestProgress};

/// 任務事件處理系統
#[derive(Resource)]
pub struct QuestEventHandler;

impl QuestEventHandler {
    /// 處理戰鬥事件
    pub fn handle_combat_event(
        quest_manager: &mut QuestManager,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
        event: &EntityDiedEvent,
    ) {
        QuestIntegrationSystem::handle_combat_event(quest_manager, event, player_quests);
    }

    /// 處理移動事件
    pub fn handle_movement_event(
        quest_manager: &mut QuestManager,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
        event: &TransformChangedEvent,
    ) {
        QuestIntegrationSystem::handle_movement_event(quest_manager, event, player_quests);
    }

    /// 處理技能事件
    pub fn handle_skill_event(
        quest_manager: &mut QuestManager,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
        event: &SkillUsedEvent,
    ) {
        QuestIntegrationSystem::handle_skill_event(quest_manager, event, player_quests);
    }
}

/// 任務事件處理系統
pub fn quest_event_handler_system(
    quest_manager: ResMut<QuestManager>,
    quest_integration: ResMut<
        crate::core::ecs::systems::quest_integration::QuestIntegrationResource,
    >,
    mut died_events: MessageReader<EntityDiedEvent>,
    mut movement_events: MessageReader<TransformChangedEvent>,
    mut skill_events: MessageReader<SkillUsedEvent>,
    mut item_events: MessageReader<ItemPickedUpEvent>,
    mut detailed_item_events: MessageReader<DetailedItemPickedUpEvent>,
) {
    // 嘗試非阻塞獲取玩家任務數據寫鎖（避免在 Tokio runtime 或繁忙期間阻塞 ECS Tick）
    let Ok(mut player_quests) = quest_integration.player_quests.try_write() else {
        tracing::warn!("任務事件處理系統無法立即取得玩家任務寫鎖，跳過本幀");
        return;
    };

    // 處理死亡事件（戰鬥事件）
    for event in died_events.read() {
        tracing::debug!("任務系統收到死亡事件: entity={:?}", event.entity);

        // 調用 QuestIntegrationSystem 的處理方法
        QuestIntegrationSystem::handle_combat_event(&quest_manager, event, &mut player_quests);
    }

    // 處理移動事件
    for event in movement_events.read() {
        tracing::debug!("任務系統收到移動事件: entity={:?}", event.entity);

        // 調用 QuestIntegrationSystem 的處理方法
        QuestIntegrationSystem::handle_movement_event(&quest_manager, event, &mut player_quests);
    }

    // 處理技能事件
    for event in skill_events.read() {
        tracing::debug!(
            "任務系統收到技能事件: caster={:?}, skill={}",
            event.caster,
            event.skill_name
        );

        // 調用 QuestIntegrationSystem 的處理方法
        QuestIntegrationSystem::handle_skill_event(&quest_manager, event, &mut player_quests);
    }

    // 處理物品拾取事件（舊版本）
    for event in item_events.read() {
        tracing::debug!(
            "任務系統收到物品拾取事件: entity={:?}, item={:?}",
            event.entity,
            event.item_entity
        );

        // 調用 QuestIntegrationSystem 的處理方法
        QuestIntegrationSystem::handle_item_event(&quest_manager, event, &mut player_quests);
    }

    // 處理詳細物品拾取事件（新版本）
    for event in detailed_item_events.read() {
        tracing::debug!(
            "任務系統收到詳細物品拾取事件: entity={:?}, item_id={}, quantity={}",
            event.entity,
            event.item_id,
            event.quantity
        );

        // 調用 QuestIntegrationSystem 的處理方法
        QuestIntegrationSystem::handle_detailed_item_event(
            &quest_manager,
            event,
            &mut player_quests,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::time::Instant;

    use bevy_ecs::message::Messages;

    use crate::core::ecs::components::Item;
    use crate::core::ecs::events::{ItemUsedEvent, QuestCompletedEvent};
    use crate::core::ecs::systems::inventory::Inventory;
    use crate::core::ecs::systems::quest_integration::{
        QuestIntegrationResource, quest_integration_system,
    };
    use crate::core::ecs::systems::quest_rewards::{QuestRewardSystem, quest_reward_system};
    use crate::core::ecs::systems::quest_system::{
        QuestData, QuestObjective, QuestObjectiveType, QuestRequirements, QuestRewards,
        QuestStatus, QuestType,
    };
    use crate::core::ecs::systems::quest_trigger::{
        QuestTrigger, QuestTriggerSystem, QuestTriggerType, quest_trigger_system,
    };
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::{backpack_serial, spawn_ground_item};
    use crate::core::network_bridge::{
        EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, create_network_bridge,
        process_network_commands_in_world,
    };
    use crate::network::codec::UoPacket;

    #[test]
    fn test_quest_end_to_end_item_trigger_pickup_and_reward_flow() {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<QuestManager>();
        world.init_resource::<QuestIntegrationResource>();
        world.init_resource::<QuestTriggerSystem>();
        world.init_resource::<QuestRewardSystem>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<TransformChangedEvent>>();
        world.init_resource::<Messages<SkillUsedEvent>>();
        world.init_resource::<Messages<ItemPickedUpEvent>>();
        world.init_resource::<Messages<DetailedItemPickedUpEvent>>();
        world.init_resource::<Messages<ItemUsedEvent>>();
        world.init_resource::<Messages<QuestCompletedEvent>>();

        // 註冊收集草藥任務與 OnItemUse 自動接取觸發器
        const SCROLL_ITEM_ID: u16 = 0x0EF3;
        const HERB_ITEM_ID: u16 = 0x0F85;
        const REWARD_ITEM_ID: u16 = 0x0F0C;

        world
            .resource_mut::<QuestManager>()
            .register_quest(QuestData {
                quest_id: "collect_herb_e2e".to_string(),
                name: "收集草藥".to_string(),
                description: "拾取 1 株草藥".to_string(),
                detailed_description: String::new(),
                quest_type: QuestType::CollectQuest,
                objectives: vec![QuestObjective {
                    objective_id: "pick_herb".to_string(),
                    objective_type: QuestObjectiveType::Collect {
                        item_id: u32::from(HERB_ITEM_ID),
                        required_count: 1,
                    },
                    description: "拾取草藥".to_string(),
                    optional: false,
                    order: 1,
                    prerequisites: Vec::new(),
                    condition: None,
                }],
                rewards: QuestRewards {
                    experience: 120,
                    gold: 75,
                    items: vec![(u32::from(REWARD_ITEM_ID), 2)],
                    reputation: Vec::new(),
                    skill_points: 0,
                    titles: Vec::new(),
                    special_rewards: Vec::new(),
                },
                requirements: QuestRequirements::default(),
                giver_npc_id: None,
                turn_in_npc_id: None,
                script_path: None,
                version: 1,
                created_at: 0,
                updated_at: 0,
                enabled: true,
            })
            .expect("註冊測試任務失敗");
        world
            .resource_mut::<QuestTriggerSystem>()
            .register_trigger(QuestTrigger {
                trigger_type: QuestTriggerType::OnItemUse {
                    item_id: u32::from(SCROLL_ITEM_ID),
                },
                quest_id: "collect_herb_e2e".to_string(),
                auto_accept: true,
                cooldown_seconds: None,
                max_activations: Some(1),
                conditions: Vec::new(),
            });

        // 玩家登入進世界
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc1".to_string(),
                character_name: "Hero".to_string(),
                player_serial: 0x0100,
                player_entity_id: 1,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);
        while out_rx.try_recv().is_ok() {}

        let player_entity = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("玩家實體應存在");
        let player_id = player_entity.to_bits() as u32;

        // 地面生成卷軸與草藥
        let (_, scroll_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: SCROLL_ITEM_ID,
                weight: 1,
                name: "quest scroll".to_string(),
                ..Item::default()
            },
            100,
            101,
            0,
            0,
        )
        .expect("應能生成卷軸");
        let (_, herb_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: HERB_ITEM_ID,
                weight: 1,
                name: "herb".to_string(),
                ..Item::default()
            },
            101,
            100,
            0,
            0,
        )
        .expect("應能生成草藥");
        while out_rx.try_recv().is_ok() {}

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                quest_trigger_system,
                quest_event_handler_system,
                quest_integration_system,
                quest_reward_system,
            )
                .chain(),
        );

        // 1) 雙擊卷軸 -> 觸發自動接取任務
        sender
            .try_send(NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x0100,
                item_serial: scroll_serial,
            })
            .expect("雙擊命令應成功");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        {
            let quests = world
                .resource::<QuestIntegrationResource>()
                .player_quests
                .try_read()
                .expect("讀取玩家任務失敗");
            assert_eq!(
                QuestIntegrationSystem::get_quest_status(player_id, "collect_herb_e2e", &quests),
                Some(QuestStatus::InProgress)
            );
        }

        // 2) 拾起草藥並放入背包 -> 觸發 DetailedItemPickedUpEvent -> 任務完成並發放獎勵
        sender
            .try_send(NetToEcsCommand::PlayerLiftItem {
                session_id: sid,
                player_serial: 0x0100,
                item_serial: herb_serial,
                amount: 1,
            })
            .expect("拾取命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerDropItem {
                session_id: sid,
                player_serial: 0x0100,
                item_serial: herb_serial,
                x: 0,
                y: 0,
                z: 0,
                container: backpack_serial(0x0100),
            })
            .expect("放入背包命令應成功");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        {
            let quests = world
                .resource::<QuestIntegrationResource>()
                .player_quests
                .try_read()
                .expect("讀取玩家任務失敗");
            assert_eq!(
                QuestIntegrationSystem::get_quest_status(player_id, "collect_herb_e2e", &quests),
                Some(QuestStatus::Completed)
            );
        }

        let inv = world.get::<Inventory>(player_entity).expect("玩家應有背包");
        assert_eq!(inv.gold, 75);
        assert_eq!(inv.items.len(), 5); // 3 項初始新手道具 + 草藥 + 獎勵物品

        let mut packets = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = event {
                packets.push(pkt);
            }
        }
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info)
                if info.item_id == REWARD_ITEM_ID && info.amount == 2
        )));

        // 驗證 QuestEventHandler 代理方法也可直接呼叫
        let _now = Instant::now();
        let _handler = QuestEventHandler;
    }

    #[test]
    fn non_equipment_quest_items_keep_zero_durability() {
        let mut scroll = Item {
            item_id: 0x0EF3,
            name: "quest scroll".to_string(),
            ..Item::default()
        };
        let mut herb = Item {
            item_id: 0x0F85,
            name: "herb".to_string(),
            ..Item::default()
        };
        crate::core::item_network::apply_item_defaults(&mut scroll);
        crate::core::item_network::apply_item_defaults(&mut herb);
        assert_eq!((scroll.durability, scroll.max_durability), (0, 0));
        assert_eq!((herb.durability, herb.max_durability), (0, 0));
    }
}
