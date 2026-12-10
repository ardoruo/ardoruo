//! 玩家死亡轉換與鬼魂狀態系統（`T-02-12`）
//!
//! 處理玩家生命值歸零後的死亡轉換流程：
//! - 掛載 [`GhostState`] 標記組件（與 [`crate::core::ecs::systems::healer`] 共用）
//! - 切換為鬼魂外觀（男性 `0x0192` / 女性 `0x0193`）
//! - 解除戰時狀態效果（`AttackTarget`、`CombatState`、`CombatEffect`、中毒與戰時旗標）
//! - 向同地圖 AOI 視野內玩家（含本人）同步鬼魂外觀更新（`0x20` / `0x77` / `0x78`）
//!
//! ## `[待確認規格]`
//! - **鬼魂移動速度限制**：是否強制步行、限制最大速度或移除坐騎加速，待對標 ServUO / ClassicUO `7.0.102.3` 後補齊。
//! - **鬼魂可見度規則**：目前於死亡當下對同地圖 AOI 視野內所有在線玩家同步鬼魂外觀；是否僅對其他鬼魂、GM 或開啟 Spirit Speak 者可見，待正式規格確認。
//! - **鬼魂染色與壽衣裝備**：目前死亡時將 `Mobile.hue_mod` / `solid_hue_mod` 設為 `0x0000` 且 `0x78 DrawObject` 暫以空裝備清單下發；死亡壽衣（Death Shroud）與屍體物品轉移由 `T-02-13` 接續實作。
//! - **非標準人型鬼魂 Body 映射**：精靈／石像鬼女性或變身狀態死亡時之鬼魂 Body ID 映射，待正式種族鬼魂規格確認。

use bevy_ecs::message::MessageReader;
use bevy_ecs::prelude::*;
use std::collections::HashSet;
use tracing::{debug, warn};

use crate::core::ecs::components::{Mobile, Player, Transform, ghost_body_for};
use crate::core::ecs::events::EntityDiedEvent;
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::combat_effects::CombatEffect;
pub use crate::core::ecs::systems::healer::GhostState;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_HIDDEN,
    MOBILE_FLAG_WAR_MODE, SessionLink, UoAppearance, is_within_aoi,
};
use crate::network::codec::UoPacket;

/// 判斷玩家實體是否應進入鬼魂狀態（已有 `GhostState` 者除外）。
#[inline]
pub fn should_enter_ghost_state(stats: &CombatStats, is_ghost: bool) -> bool {
    !is_ghost && !stats.is_alive()
}

/// 將死亡玩家轉換為鬼魂狀態並同步周邊玩家視野。
///
/// 同時監聽 [`EntityDiedEvent`] 與掃描血量歸零但尚未掛載 [`GhostState`] 之玩家，
/// 確保不論由戰鬥攻擊、流血、PvP 或其他系統觸發死亡皆能可靠完成狀態轉換。
#[allow(clippy::type_complexity)]
pub fn player_death_transition_system(
    mut commands: Commands,
    mut death_events: MessageReader<EntityDiedEvent>,
    mut players: Query<
        (
            Entity,
            &CombatStats,
            Option<&mut CombatState>,
            Option<&mut Mobile>,
            &Transform,
            &SessionLink,
            &mut UoAppearance,
        ),
        (With<Player>, Without<GhostState>),
    >,
    observers: Query<(Entity, &Transform, &SessionLink), With<Player>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let mut dead_entities: HashSet<Entity> = death_events.read().map(|ev| ev.entity).collect();

    for (entity, stats, _, _, _, _, _) in players.iter() {
        if !stats.is_alive() {
            dead_entities.insert(entity);
        }
    }

    if dead_entities.is_empty() {
        return;
    }

    for entity in dead_entities {
        let Ok((_, stats, combat_state_opt, mobile_opt, transform, link, mut appearance)) =
            players.get_mut(entity)
        else {
            continue;
        };

        if !should_enter_ghost_state(stats, false) {
            continue;
        }

        // 1. 掛載鬼魂標記並清除戰時目標與戰鬥效果
        commands
            .entity(entity)
            .insert(GhostState)
            .remove::<AttackTarget>()
            .remove::<CombatEffect>();

        if let Some(mut combat_state) = combat_state_opt {
            combat_state.end_combat();
        }

        // 2. 切換鬼魂外觀並清除戰時／隱身狀態旗標
        let ghost_body = ghost_body_for(appearance.body_type);
        appearance.status_flags &= !(MOBILE_FLAG_WAR_MODE | MOBILE_FLAG_HIDDEN);

        let (effective_body, effective_hue) = if let Some(mut mobile) = mobile_opt {
            mobile.apply_appearance_mod(ghost_body, Some(0), Some(0));
            mobile.hidden = false;
            mobile.allowed_stealth_steps = 0;
            mobile.is_stunned = false;
            mobile.poison_state = None;
            (
                mobile.effective_body(appearance.body_type),
                mobile.effective_hue(appearance.hue),
            )
        } else {
            appearance.body_type = ghost_body;
            appearance.hue = 0;
            (ghost_body, 0)
        };

        debug!(
            "👻 玩家 0x{:08X} 死亡並切換為鬼魂狀態 (body=0x{:04X})",
            link.player_serial, effective_body
        );

        let Some(bridge) = bridge.as_deref_mut() else {
            continue;
        };

        let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let z = transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
        let direction = transform.facing;
        let status_flags = appearance.status_flags;
        let notoriety = appearance.notoriety;

        // 3. 同步鬼魂外觀至本人與同地圖 AOI 視野內玩家
        // `[待確認規格]` 鬼魂可見度過濾規則（全體可見或僅鬼魂/GM/Spirit Speak 可見）
        for (obs_entity, obs_transform, obs_link) in observers.iter() {
            if obs_transform.map_id != transform.map_id {
                continue;
            }
            if !is_within_aoi(
                i32::from(x),
                i32::from(y),
                obs_transform.position.x.round() as i32,
                obs_transform.position.y.round() as i32,
                DEFAULT_AOI_VIEW_RADIUS,
            ) {
                continue;
            }

            if obs_entity == entity
                && let Err(err) = bridge.send_event(
                    obs_link.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                        serial: link.player_serial,
                        body_type: effective_body,
                        hue: effective_hue,
                        status_flags,
                        x,
                        y,
                        direction,
                        z,
                    }),
                )
            {
                warn!(
                    "發送鬼魂 DrawPlayer (0x20) 至 {} 失敗: {}",
                    obs_link.session_id, err
                );
            }

            if let Err(err) = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                    serial: link.player_serial,
                    body_type: effective_body,
                    x,
                    y,
                    z,
                    direction,
                    hue: effective_hue,
                    status_flags,
                    notoriety,
                }),
            ) {
                warn!(
                    "發送鬼魂 UpdateMobile (0x77) 至 {} 失敗: {}",
                    obs_link.session_id, err
                );
            }

            if let Err(err) = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                    serial: link.player_serial,
                    body_type: effective_body,
                    x,
                    y,
                    z,
                    direction,
                    hue: effective_hue,
                    status_flags,
                    notoriety,
                    items: Vec::new(),
                }),
            ) {
                warn!(
                    "發送鬼魂 DrawObject (0x78) 至 {} 失敗: {}",
                    obs_link.session_id, err
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{
        BODY_GHOST_FEMALE, BODY_GHOST_MALE, BODY_HUMAN_FEMALE, BODY_HUMAN_MALE, Item,
    };
    use crate::core::ecs::systems::combat::Combatant;
    use crate::core::ecs::systems::combat_effects::EffectType;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::{ItemLocation, reject};
    use crate::core::network_bridge::{
        MOBILE_FLAG_WAR_MODE, NetToEcsCommand, NetToEcsSender, SessionId, create_network_bridge,
        process_network_commands_in_world,
    };
    use bevy_ecs::message::Messages;
    use glam::Vec3;
    use std::net::SocketAddr;
    use tokio::sync::mpsc;

    fn setup_world_with_bridge() -> (World, NetToEcsSender) {
        let mut world = World::new();
        let (net_tx, bridge) = create_network_bridge(64, 64);
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());
        world.init_resource::<Messages<EntityDiedEvent>>();
        (world, net_tx)
    }

    fn join_player(
        world: &mut World,
        serial: u32,
        body_type: u16,
        x: f32,
        y: f32,
        hp: u16,
    ) -> (Entity, SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = mpsc::channel(32);
        let sid = SessionId(u64::from(serial));
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("valid test socket addr");
        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            bridge.register_session(sid, addr, tx);
            if let Some(entry) = bridge.session_entry_mut(sid) {
                entry.in_world = true;
                entry.player_serial = Some(serial);
            }
        }

        let stats = CombatStats {
            hit_points: hp,
            ..CombatStats::default()
        };

        let entity = world
            .spawn((
                Player::new(
                    &format!("acc_{serial:x}"),
                    &format!("player_{serial:x}"),
                    serial,
                ),
                Combatant,
                stats,
                CombatState::default(),
                Mobile::default(),
                Transform {
                    position: Vec3::new(x, y, 0.0),
                    map_id: 0,
                    facing: 2,
                    ..Default::default()
                },
                SessionLink {
                    session_id: sid,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                UoAppearance {
                    body_type,
                    hue: 0x83EA,
                    status_flags: MOBILE_FLAG_WAR_MODE,
                    notoriety: 0x01,
                },
            ))
            .id();

        if let Some(entry) = world
            .resource_mut::<EcsNetworkBridge>()
            .session_entry_mut(sid)
        {
            entry.ecs_entity = Some(entity);
        }
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);

        (entity, sid, rx)
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut packets = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }
        packets
    }

    #[test]
    fn player_death_transitions_to_ghost_clears_effects_and_syncs_appearance() {
        let (mut world, _) = setup_world_with_bridge();
        let (dead_male, _, mut male_rx) =
            join_player(&mut world, 0x0000_1001, BODY_HUMAN_MALE, 100.0, 100.0, 0);
        let (dead_female, _, mut female_rx) =
            join_player(&mut world, 0x0000_1002, BODY_HUMAN_FEMALE, 102.0, 100.0, 0);
        let (observer, _, mut obs_rx) =
            join_player(&mut world, 0x0000_1003, BODY_HUMAN_MALE, 105.0, 100.0, 100);

        // 掛載戰時狀態與效果
        world.entity_mut(dead_male).insert((
            AttackTarget { target: observer },
            CombatEffect::new_damage_over_time(EffectType::Bleeding, 5, 10.0, 1.0, Some(observer)),
        ));
        if let Some(mut cs) = world.get_mut::<CombatState>(dead_male) {
            cs.start_combat(observer);
        }

        let mut schedule = Schedule::default();
        schedule.add_systems(player_death_transition_system);
        schedule.run(&mut world);

        // 確認兩位死亡玩家皆已進入 GhostState
        assert!(world.get::<GhostState>(dead_male).is_some());
        assert!(world.get::<GhostState>(dead_female).is_some());
        assert!(world.get::<GhostState>(observer).is_none());

        // 確認戰時狀態與效果已清除
        assert!(world.get::<AttackTarget>(dead_male).is_none());
        assert!(world.get::<CombatEffect>(dead_male).is_none());
        assert!(
            !world
                .get::<CombatState>(dead_male)
                .expect("combat state")
                .in_combat
        );
        assert_eq!(
            world
                .get::<UoAppearance>(dead_male)
                .expect("appearance")
                .status_flags
                & MOBILE_FLAG_WAR_MODE,
            0
        );

        // 確認鬼魂外觀覆蓋正確
        let male_mobile = world.get::<Mobile>(dead_male).expect("mobile");
        assert_eq!(male_mobile.effective_body(BODY_HUMAN_MALE), BODY_GHOST_MALE);
        let female_mobile = world.get::<Mobile>(dead_female).expect("mobile");
        assert_eq!(
            female_mobile.effective_body(BODY_HUMAN_FEMALE),
            BODY_GHOST_FEMALE
        );

        // 確認本人與周邊玩家皆收到鬼魂外觀更新（0x0192 / 0x0193）
        let male_pkts = drain_packets(&mut male_rx);
        assert!(male_pkts.iter().any(|p| matches!(
            p,
            UoPacket::DrawPlayer { serial: 0x0000_1001, body_type, .. }
                if *body_type == BODY_GHOST_MALE
        )));
        let _ = drain_packets(&mut female_rx);

        let obs_pkts = drain_packets(&mut obs_rx);
        assert!(obs_pkts.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMobile { serial: 0x0000_1001, body_type, .. }
                if *body_type == BODY_GHOST_MALE
        )));
        assert!(obs_pkts.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject { serial: 0x0000_1002, body_type, .. }
                if *body_type == BODY_GHOST_FEMALE
        )));
    }

    #[test]
    fn ghost_cannot_attack_or_lift_items() {
        let (mut world, net_tx) = setup_world_with_bridge();
        let (ghost, ghost_sid, mut ghost_rx) =
            join_player(&mut world, 0x0000_2001, BODY_HUMAN_MALE, 100.0, 100.0, 0);
        let (_target, _, _) =
            join_player(&mut world, 0x0000_2002, BODY_HUMAN_MALE, 101.0, 100.0, 100);

        // 執行死亡轉換進入鬼魂狀態
        let mut schedule = Schedule::default();
        schedule.add_systems(player_death_transition_system);
        schedule.run(&mut world);
        let _ = drain_packets(&mut ghost_rx);

        // 生成一個可移動地面物品
        let item_entity = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    name: "Gold Coin".to_string(),
                    amount: 10,
                    movable: true,
                    stackable: true,
                    weight: 1,
                    ..Item::default()
                },
                ItemLocation::Ground,
                Transform {
                    position: Vec3::new(100.0, 101.0, 0.0),
                    map_id: 0,
                    ..Default::default()
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(item_entity, 0x4000_0010);

        // 嘗試以鬼魂身份發起攻擊與拾取物品
        net_tx
            .try_send(NetToEcsCommand::PlayerAttackRequest {
                session_id: ghost_sid,
                attacker_serial: 0x0000_2001,
                target_serial: 0x0000_2002,
            })
            .expect("send attack");
        net_tx
            .try_send(NetToEcsCommand::PlayerLiftItem {
                session_id: ghost_sid,
                player_serial: 0x0000_2001,
                item_serial: 0x4000_0010,
                amount: 1,
            })
            .expect("send lift");

        process_network_commands_in_world(&mut world);

        // 鬼魂不得進入攻擊狀態
        assert!(world.get::<AttackTarget>(ghost).is_none());
        assert!(
            !world
                .get::<CombatState>(ghost)
                .expect("combat state")
                .in_combat
        );

        // 鬼魂拾取物品應被拒絕並收到 LiftReject
        let pkts = drain_packets(&mut ghost_rx);
        assert!(pkts.iter().any(|p| matches!(
            p,
            UoPacket::LiftReject { reason } if *reason == reject::CANNOT_LIFT
        )));
        assert_eq!(
            *world.get::<ItemLocation>(item_entity).expect("location"),
            ItemLocation::Ground
        );
    }
}
