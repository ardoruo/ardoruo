//! 共用音效封包（`0x54` `PlaySoundEffectPacket`）
//!
//! 統一封裝玩家座標轉換、操作者單發與 AOI 範圍廣播，避免各系統重複實作
//! 標準 12-byte `0x54` 音效封包建構與座標邊界處理。

use bevy_ecs::prelude::*;
use tracing::debug;

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::item::WeaponType;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::ITEM_ID_GOLD;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, is_within_aoi,
};
use crate::network::codec::UoPacket;
use crate::network::packets::server::PlaySoundEffectPacket;

/// 金幣放置音效（單枚 / 極少量，`amount <= 1`）
pub const SOUND_GOLD_DROP_SMALL: u16 = 0x0035;
/// 金幣放置音效（中量堆疊，`2..=5`）
pub const SOUND_GOLD_DROP_MEDIUM: u16 = 0x0036;
/// 金幣放置音效（大量堆疊，`amount > 5`）
pub const SOUND_GOLD_DROP_LARGE: u16 = 0x0037;
/// 一般物品放入容器預設音效
pub const SOUND_ITEM_DROP_DEFAULT: u16 = 0x0048;
/// 物品拾取音效
pub const SOUND_ITEM_LIFT: u16 = 0x0057;
/// 裝備穿戴音效
pub const SOUND_ITEM_EQUIP: u16 = 0x0057;
/// 近戰攻擊命中預設音效
pub const SOUND_COMBAT_HIT: u16 = 0x023B;
/// 近戰攻擊揮空預設音效
pub const SOUND_COMBAT_MISS: u16 = 0x0238;
/// 格擋成功音效
pub const SOUND_COMBAT_PARRY: u16 = 0x0145;
/// 刀劍／斧類命中音效
pub const SOUND_SWORD_HIT: u16 = 0x023B;
/// 刀劍／斧類揮空音效
pub const SOUND_SWORD_MISS: u16 = 0x023A;
/// 鈍器／長杖命中音效
pub const SOUND_MACE_HIT: u16 = 0x013B;
/// 鈍器／長杖揮空音效
pub const SOUND_MACE_MISS: u16 = 0x0238;
/// 刺擊（匕首／長矛）命中音效
pub const SOUND_FENCING_HIT: u16 = 0x023C;
/// 刺擊（匕首／長矛）揮空音效
pub const SOUND_FENCING_MISS: u16 = 0x0239;
/// 弓箭／十字弓射擊音效
pub const SOUND_BOW_SHOOT: u16 = 0x0234;
/// 投擲武器命中音效
pub const SOUND_THROWING_HIT: u16 = 0x05D2;
/// 空手拳擊命中音效
pub const SOUND_FIST_HIT: u16 = 0x013D;
/// 空手拳擊揮空音效
pub const SOUND_FIST_MISS: u16 = 0x0238;

/// 依武器類型與命中結果查詢對應的 UO `0x54` 戰鬥音效 ID
pub fn weapon_attack_sound(weapon_type: Option<WeaponType>, hit: bool) -> u16 {
    match weapon_type {
        Some(WeaponType::Sword | WeaponType::Axe) => {
            if hit {
                SOUND_SWORD_HIT
            } else {
                SOUND_SWORD_MISS
            }
        }
        Some(WeaponType::Mace | WeaponType::Staff) => {
            if hit {
                SOUND_MACE_HIT
            } else {
                SOUND_MACE_MISS
            }
        }
        Some(WeaponType::Spear | WeaponType::Dagger) => {
            if hit {
                SOUND_FENCING_HIT
            } else {
                SOUND_FENCING_MISS
            }
        }
        Some(WeaponType::Bow | WeaponType::Crossbow) => {
            if hit {
                SOUND_BOW_SHOOT
            } else {
                SOUND_FENCING_MISS
            }
        }
        Some(WeaponType::Throwing) => {
            if hit {
                SOUND_THROWING_HIT
            } else {
                SOUND_SWORD_MISS
            }
        }
        Some(WeaponType::Fist) | None => {
            if hit {
                SOUND_FIST_HIT
            } else {
                SOUND_FIST_MISS
            }
        }
    }
}

/// 依生物 `Body ID` 查詢受擊音效（Hurt Sound）
pub fn creature_hurt_sound(body_id: u16) -> u16 {
    match body_id {
        // 人類／精靈／石像鬼（男）
        0x0190 | 0x025D | 0x029A => 0x0156,
        // 人類／精靈／石像鬼（女）
        0x0191 | 0x025E | 0x029B => 0x014D,
        // 老鼠／巨鼠
        0x00EE | 0x00D7 => 0x00CE,
        // 鱷魚
        0x00CA => 0x0296,
        // 鹿
        0x00EA | 0x00ED => 0x0084,
        // 狼／犬
        0x00E1 | 0x0017 | 0x0019 | 0x001B | 0x00D9 => 0x00E7,
        // 熊
        0x00D3 | 0x00D4 | 0x00A7 => 0x00A5,
        // 蛇／巨蛇
        0x0015 | 0x0034 => 0x00DD,
        // 蜘蛛
        0x0014 | 0x001C | 0x00AD => 0x0185,
        // 獸人 Orc
        0x0007 | 0x0011 | 0x0029 | 0x008C | 0x00BD => 0x01B2,
        // 食人魔／雙頭怪／巨魔
        0x0001 | 0x0002 | 0x0035..=0x0037 => 0x01AF,
        // 骷髏
        0x0032 | 0x0038 | 0x0039 | 0x0093 => 0x01C5,
        // 殭屍
        0x0003 => 0x01DB,
        // 巫妖
        0x0018 | 0x004E | 0x004F => 0x019E,
        // 巨龍／飛龍
        0x000C | 0x003B..=0x003D | 0x006A => 0x016C,
        // 其餘預設
        _ => 0x0156,
    }
}

/// 依生物 `Body ID` 查詢死亡慘叫音效（Death Sound）
pub fn creature_death_sound(body_id: u16) -> u16 {
    match body_id {
        // 人類／精靈／石像鬼（男）
        0x0190 | 0x025D | 0x029A => 0x015A,
        // 人類／精靈／石像鬼（女）
        0x0191 | 0x025E | 0x029B => 0x0151,
        // 老鼠／巨鼠
        0x00EE | 0x00D7 => 0x00CF,
        // 鱷魚
        0x00CA => 0x0297,
        // 鹿
        0x00EA | 0x00ED => 0x0085,
        // 狼／犬
        0x00E1 | 0x0017 | 0x0019 | 0x001B | 0x00D9 => 0x00E8,
        // 熊
        0x00D3 | 0x00D4 | 0x00A7 => 0x00A6,
        // 蛇／巨蛇
        0x0015 | 0x0034 => 0x00DE,
        // 蜘蛛
        0x0014 | 0x001C | 0x00AD => 0x0186,
        // 獸人 Orc
        0x0007 | 0x0011 | 0x0029 | 0x008C | 0x00BD => 0x01B3,
        // 食人魔／雙頭怪／巨魔
        0x0001 | 0x0002 | 0x0035..=0x0037 => 0x01B0,
        // 骷髏
        0x0032 | 0x0038 | 0x0039 | 0x0093 => 0x01C6,
        // 殭屍
        0x0003 => 0x01DC,
        // 巫妖
        0x0018 | 0x004E | 0x004F => 0x019F,
        // 巨龍／飛龍
        0x000C | 0x003B..=0x003D | 0x006A => 0x016D,
        // 其餘預設
        _ => 0x015A,
    }
}

/// 建構標準 ClassicUO `0x54` Play Sound Effect 原始封包（12 bytes）
pub fn build_raw_sound_packet(sound_id: u16, x: u16, y: u16, z: i8) -> Vec<u8> {
    PlaySoundEffectPacket::new(sound_id, x, y, i16::from(z)).encode()
}

/// 依物品圖形編號與數量查詢放入容器時的音效 ID
pub fn item_container_drop_sound(item_id: u16, amount: u32) -> u16 {
    if item_id == ITEM_ID_GOLD {
        if amount <= 1 {
            SOUND_GOLD_DROP_SMALL
        } else if amount <= 5 {
            SOUND_GOLD_DROP_MEDIUM
        } else {
            SOUND_GOLD_DROP_LARGE
        }
    } else {
        SOUND_ITEM_DROP_DEFAULT
    }
}

/// 從實體的 [`Transform`] 取得符合 `0x54` 封包範圍的 `(x, y, z, map_id)`
pub fn player_sound_position(world: &World, entity: Entity) -> Option<(u16, u16, i8, u8)> {
    let transform = world.get::<Transform>(entity)?;
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    Some((x, y, z, transform.map_id))
}

/// 建構 `0x54` 音效封包
pub fn build_sound_packet(serial: u32, sound_id: u16, x: u16, y: u16, z: i8) -> UoPacket {
    UoPacket::Sound {
        serial,
        sound_id,
        x,
        y,
        z,
    }
}

/// 單發音效封包給指定會話（使用標準 12-byte `0x54` 格式）
pub fn send_sound_to_session(
    world: &mut World,
    session_id: SessionId,
    _serial: u32,
    sound_id: u16,
    x: u16,
    y: u16,
    z: i8,
) {
    let raw = build_raw_sound_packet(sound_id, x, y, z);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendRawPacket(raw))
    {
        debug!("⚠️ 音效封包送往 {} 失敗: {}", session_id, e);
    }
}

/// 向目標座標 AOI 範圍內的玩家廣播音效封包
#[allow(clippy::too_many_arguments)]
pub fn broadcast_sound_in_aoi(
    world: &mut World,
    map_id: u8,
    serial: u32,
    sound_id: u16,
    x: u16,
    y: u16,
    z: i8,
    except: Option<SessionId>,
) {
    let tx_i32 = i32::from(x);
    let ty_i32 = i32::from(y);
    let recipients: Vec<SessionId> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter(|(t, link)| {
                let px = t.position.x.round() as i32;
                let py = t.position.y.round() as i32;
                t.map_id == map_id
                    && is_within_aoi(tx_i32, ty_i32, px, py, DEFAULT_AOI_VIEW_RADIUS)
                    && Some(link.session_id) != except
            })
            .map(|(_, link)| link.session_id)
            .collect()
    };
    for sid in recipients {
        send_sound_to_session(world, sid, serial, sound_id, x, y, z);
    }
}

/// 依執行動作玩家的 `Transform` 與序號發送音效（支援單發或 AOI 廣播）
pub fn send_player_action_sound(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    sound_id: u16,
    broadcast: bool,
) {
    let Some((x, y, z, map_id)) = player_sound_position(world, player) else {
        return;
    };
    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(player))
        .unwrap_or(0);
    if broadcast {
        broadcast_sound_in_aoi(world, map_id, serial, sound_id, x, y, z, None);
    } else {
        send_sound_to_session(world, session_id, serial, sound_id, x, y, z);
    }
}

/// `0x54` 原始音效封包 `(sound_id, x, y, z)` 清單（供音效斷言使用）。
#[cfg(test)]
pub(crate) fn raw_sound_triples(events: &[EcsToNetEvent]) -> Vec<(u16, u16, u16, i8)> {
    events
        .iter()
        .filter_map(|event| {
            let EcsToNetEvent::SendRawPacket(raw) = event else {
                return None;
            };
            (raw.len() == 12 && raw[0] == 0x54 && raw[1] != 0).then(|| {
                (
                    u16::from_be_bytes([raw[2], raw[3]]),
                    u16::from_be_bytes([raw[6], raw[7]]),
                    u16::from_be_bytes([raw[8], raw[9]]),
                    i16::from_be_bytes([raw[10], raw[11]]) as i8,
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use glam::Vec3;
    use tokio::sync::mpsc;

    use super::*;
    use crate::core::network_bridge::create_network_bridge;

    fn spawn_test_player(
        world: &mut World,
        session_id: SessionId,
        serial: u32,
        x: f32,
        y: f32,
        z: f32,
        map_id: u8,
    ) -> Entity {
        let entity = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(x, y, z), map_id, 0),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        entity
    }

    fn drain_raw_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = event {
                out.push(raw);
            }
        }
        out
    }

    #[test]
    fn test_item_container_drop_sound_distinguishes_gold() {
        assert_eq!(
            item_container_drop_sound(ITEM_ID_GOLD, 1),
            SOUND_GOLD_DROP_SMALL
        );
        assert_eq!(
            item_container_drop_sound(ITEM_ID_GOLD, 5),
            SOUND_GOLD_DROP_MEDIUM
        );
        assert_eq!(
            item_container_drop_sound(ITEM_ID_GOLD, 100),
            SOUND_GOLD_DROP_LARGE
        );
        assert_eq!(
            item_container_drop_sound(0x0E75, 1),
            SOUND_ITEM_DROP_DEFAULT
        );
    }

    #[test]
    fn test_player_sound_position_clamps_bounds() {
        let mut world = World::new();
        let e1 = world
            .spawn(Transform::new(Vec3::new(-5.0, 70000.0, 200.0), 1, 0))
            .id();
        assert_eq!(
            player_sound_position(&world, e1),
            Some((0, u16::MAX, i8::MAX, 1))
        );

        let e2 = world
            .spawn(Transform::new(Vec3::new(100.4, 200.6, -200.0), 0, 0))
            .id();
        assert_eq!(
            player_sound_position(&world, e2),
            Some((100, 201, i8::MIN, 0))
        );

        let e3 = world.spawn_empty().id();
        assert_eq!(player_sound_position(&world, e3), None);
    }

    #[test]
    fn test_send_player_action_sound_unicast_and_aoi_broadcast() {
        let (sender, mut bridge) = create_network_bridge(16, 16);
        let sid_actor = sender.allocate_session_id();
        let sid_near = sender.allocate_session_id();
        let sid_far = sender.allocate_session_id();
        let (tx_actor, mut rx_actor) = sender.create_outbound_channel();
        let (tx_near, mut rx_near) = sender.create_outbound_channel();
        let (tx_far, mut rx_far) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        bridge.register_session(sid_actor, addr, tx_actor);
        bridge.register_session(sid_near, addr, tx_near);
        bridge.register_session(sid_far, addr, tx_far);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();

        let actor = spawn_test_player(&mut world, sid_actor, 0x1001, 100.0, 100.0, 5.0, 0);
        spawn_test_player(&mut world, sid_near, 0x1002, 103.0, 102.0, 0.0, 0);
        spawn_test_player(&mut world, sid_far, 0x1003, 500.0, 500.0, 0.0, 0);

        send_player_action_sound(&mut world, sid_actor, actor, SOUND_GOLD_DROP_LARGE, false);
        let actor_pkts = drain_raw_packets(&mut rx_actor);
        assert_eq!(actor_pkts.len(), 1);
        assert_eq!(
            actor_pkts.first(),
            Some(&build_raw_sound_packet(SOUND_GOLD_DROP_LARGE, 100, 100, 5))
        );
        assert!(drain_raw_packets(&mut rx_near).is_empty());
        assert!(drain_raw_packets(&mut rx_far).is_empty());

        send_player_action_sound(&mut world, sid_actor, actor, SOUND_ITEM_DROP_DEFAULT, true);
        let actor_pkts = drain_raw_packets(&mut rx_actor);
        let near_pkts = drain_raw_packets(&mut rx_near);
        let far_pkts = drain_raw_packets(&mut rx_far);
        assert_eq!(actor_pkts.len(), 1);
        assert_eq!(
            actor_pkts.first(),
            Some(&build_raw_sound_packet(
                SOUND_ITEM_DROP_DEFAULT,
                100,
                100,
                5
            ))
        );
        assert_eq!(near_pkts.len(), 1);
        assert_eq!(
            near_pkts.first(),
            Some(&build_raw_sound_packet(
                SOUND_ITEM_DROP_DEFAULT,
                100,
                100,
                5
            ))
        );
        assert!(far_pkts.is_empty());
    }

    #[test]
    fn test_weapon_and_creature_sound_mappings() {
        assert_eq!(
            weapon_attack_sound(Some(WeaponType::Sword), true),
            SOUND_SWORD_HIT
        );
        assert_eq!(
            weapon_attack_sound(Some(WeaponType::Sword), false),
            SOUND_SWORD_MISS
        );
        assert_eq!(
            weapon_attack_sound(Some(WeaponType::Mace), true),
            SOUND_MACE_HIT
        );
        assert_eq!(
            weapon_attack_sound(Some(WeaponType::Dagger), true),
            SOUND_FENCING_HIT
        );
        assert_eq!(
            weapon_attack_sound(Some(WeaponType::Bow), true),
            SOUND_BOW_SHOOT
        );
        assert_eq!(weapon_attack_sound(None, true), SOUND_FIST_HIT);

        // 老鼠、鱷魚、人類男女受擊與死亡音效各自不同
        assert_eq!(creature_hurt_sound(0x00EE), 0x00CE);
        assert_eq!(creature_death_sound(0x00EE), 0x00CF);
        assert_eq!(creature_hurt_sound(0x00CA), 0x0296);
        assert_eq!(creature_death_sound(0x00CA), 0x0297);
        assert_eq!(creature_hurt_sound(0x0190), 0x0156);
        assert_eq!(creature_death_sound(0x0190), 0x015A);
        assert_eq!(creature_hurt_sound(0x0191), 0x014D);
        assert_eq!(creature_death_sound(0x0191), 0x0151);
    }
}
