//! 區域進出系統提示通知系統（`T-01-04`）
//!
//! 訂閱區域進出事件，僅針對具備 [`Player`] 與 [`SessionLink`] 的玩家實體，
//! 透過 [`EcsNetworkBridge`] 下發進入／離開城鎮衛兵區或特定區域的系統提示訊息。
//!
//! # 假設模組路徑（前置依賴 `T-01-03`）
//! 本工作區尚未合入 `T-01-03` 進出區域事件實作，故暫於本模組定義 [`RegionTransitionEvent`]
//! 作為介面契約。待 `T-01-03` 合入 `crate::core::ecs::events::RegionTransitionEvent`
//! （或 `crate::core::region`）後，直接替換 import 並移除本檔暫代定義即可。

use bevy_ecs::{message::MessageReader, prelude::*};
use tracing::{debug, warn};

use crate::core::ecs::components::Player;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::core::region::{RegionDefinition, RegionId, RegionKind, RegionRegistry};
use crate::network::codec::UoPacket;

/// 系統訊息來源序列號（UO 慣例 `0xFFFF_FFFF`）。
const SYSTEM_SERIAL: u32 = 0xFFFF_FFFF;
/// 系統訊息來源外觀（UO 慣例 `0xFFFF`）。
const SYSTEM_BODY_TYPE: u16 = 0xFFFF;

/// `[待確認規格]` 系統訊息封包色相（暫沿用專案 `world_objects::send_sys_message` 之 `0x03B2`；
/// 待確認是否依進入／離開保護區區分 Hue）。
const DEFAULT_NOTICE_HUE: u16 = 0x03B2;

/// `[待確認規格]` 系統訊息封包語音類型（暫沿用 `0x00`，待確認是否改用 `0x06` System）。
const DEFAULT_SPEECH_TYPE: u8 = 0x00;

/// `[待確認規格]` 系統訊息封包字型（暫沿用 `3`）。
const DEFAULT_FONT: u16 = 3;

/// `[待確認規格]` 進出區域事件契約（假設前置 `T-01-03` 產出型別，預計位於 `crate::core::ecs::events`）。
#[derive(Event, Message, Debug, Clone, PartialEq, Eq)]
pub struct RegionTransitionEvent {
    /// 跨越區域邊界的實體
    pub entity: Entity,
    /// 離開的區域識別碼（`None` 表示先前無所屬區域）
    pub from_region: Option<RegionId>,
    /// 進入的區域識別碼（`None` 表示離開後無所屬區域）
    pub to_region: Option<RegionId>,
}

/// 區域邊界跨越方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionNoticeKind {
    Enter,
    Leave,
}

/// 依區域定義與進出方向組裝系統提示文字。
///
/// `[待確認規格]`：
/// 1. 提示文字樣板語言（英文 ServUO 樣板 vs 繁體中文）與各 [`RegionKind`] 是否皆需通知
///    （目前 `GuardZone` 使用衛兵保護區樣板；`Dungeon` / `SafeZone` / `HousingAllowed` / `Wilderness`
///    使用通用區域名稱樣板，實際野外預設區是否靜默待確認）。
pub fn format_region_notice(region: &RegionDefinition, direction: RegionNoticeKind) -> String {
    match (region.kind(), direction) {
        (RegionKind::GuardZone, RegionNoticeKind::Enter) => {
            "You have entered the protection of the town guards.".to_string()
        }
        (RegionKind::GuardZone, RegionNoticeKind::Leave) => {
            "You have left the protection of the town guards.".to_string()
        }
        (_, RegionNoticeKind::Enter) => {
            format!("You have entered {}.", region.name())
        }
        (_, RegionNoticeKind::Leave) => {
            format!("You have left {}.", region.name())
        }
    }
}

/// 建立區域系統提示封包。
///
/// `[待確認規格]`：封包格式暫採用專案既有 `UoPacket::MessageUnicode` (`0xAE`)；
/// 待確認是否改用 `0x1C MessageAscii` 或 Cliloc (`0xC1`)。
pub fn build_region_notice_packet(text: impl Into<String>) -> UoPacket {
    UoPacket::MessageUnicode {
        serial: SYSTEM_SERIAL,
        body_type: SYSTEM_BODY_TYPE,
        speech_type: DEFAULT_SPEECH_TYPE,
        hue: DEFAULT_NOTICE_HUE,
        font: DEFAULT_FONT,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.into(),
    }
}

/// 處理單筆區域轉換事件，產出對應的系統提示文字清單（先離開舊區、再進入新區）。
fn collect_transition_notices(
    registry: &RegionRegistry,
    event: &RegionTransitionEvent,
) -> Vec<String> {
    if event.from_region == event.to_region {
        return Vec::new();
    }

    let mut notices = Vec::with_capacity(2);

    if let Some(ref from_id) = event.from_region {
        match registry.get(from_id) {
            Some(region) => notices.push(format_region_notice(region, RegionNoticeKind::Leave)),
            None => warn!(
                entity = ?event.entity,
                region_id = %from_id.as_str(),
                "離開區域事件找不到對應區域定義，略過離開提示"
            ),
        }
    }

    if let Some(ref to_id) = event.to_region {
        match registry.get(to_id) {
            Some(region) => notices.push(format_region_notice(region, RegionNoticeKind::Enter)),
            None => warn!(
                entity = ?event.entity,
                region_id = %to_id.as_str(),
                "進入區域事件找不到對應區域定義，略過進入提示"
            ),
        }
    }

    notices
}

/// 區域註冊表 ECS 資源包裝（避免直接對純資料模組 `core::region::RegionRegistry` 施加 ECS 依賴）。
#[derive(Resource, Default, Clone, Debug)]
pub struct RegionRegistryResource(pub RegionRegistry);

impl From<RegionRegistry> for RegionRegistryResource {
    fn from(registry: RegionRegistry) -> Self {
        Self(registry)
    }
}

/// 判斷指定地圖與座標是否位於安全區或衛兵保護區（`is_safe || is_guarded`）。
///
/// 若 `RegionRegistryResource` 存在則優先查詢統一區域規則；
/// 僅在 `RegionRegistryResource` 未掛載時回退檢查舊版 `GuardedRegions` 矩形邊界。
pub fn is_position_in_protected_zone(
    registry: Option<&RegionRegistryResource>,
    guarded_regions: Option<&crate::core::ecs::systems::guards::GuardedRegions>,
    map_id: u8,
    x: f32,
    y: f32,
) -> bool {
    if let Some(reg) = registry {
        let Ok(facet) = crate::core::region::MapFacet::try_from(map_id) else {
            return false;
        };
        let ux = x.max(0.0).round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let uy = y.max(0.0).round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let rules = reg.0.rules_at(facet, ux, uy);
        return rules.is_safe || rules.is_guarded;
    }
    if let Some(legacy) = guarded_regions {
        let ix = x.round() as i32;
        let iy = y.round() as i32;
        return legacy.regions.iter().any(|zone| {
            zone.map_id == map_id
                && ix >= zone.min_x
                && ix <= zone.max_x
                && iy >= zone.min_y
                && iy <= zone.max_y
        });
    }
    false
}

/// 雙向安全區檢查：攻擊者或目標任一方位於安全區／衛兵保護區即回傳 `true`。
pub fn is_pair_in_protected_zone(
    registry: Option<&RegionRegistryResource>,
    guarded_regions: Option<&crate::core::ecs::systems::guards::GuardedRegions>,
    a_map_id: u8,
    a_x: f32,
    a_y: f32,
    b_map_id: u8,
    b_x: f32,
    b_y: f32,
) -> bool {
    is_position_in_protected_zone(registry, guarded_regions, a_map_id, a_x, a_y)
        || is_position_in_protected_zone(registry, guarded_regions, b_map_id, b_x, b_y)
}

/// Bevy ECS 系統：訂閱 [`RegionTransitionEvent`] 並向玩家出站通道發送區域提示封包。
///
/// 非玩家實體（缺少 [`Player`] 或 [`SessionLink`]）會被安全略過，不觸發任何出站事件。
pub fn region_notice_system(
    events: Option<MessageReader<RegionTransitionEvent>>,
    registry: Option<Res<RegionRegistryResource>>,
    players: Query<&SessionLink, With<Player>>,
    bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let (Some(mut events), Some(registry), Some(mut bridge)) = (events, registry, bridge) else {
        return;
    };

    for event in events.read() {
        let Ok(session_link) = players.get(event.entity) else {
            continue;
        };

        for text in collect_transition_notices(&registry.0, event) {
            let packet = build_region_notice_packet(text);
            if let Err(err) =
                bridge.send_event(session_link.session_id, EcsToNetEvent::SendPacket(packet))
            {
                debug!(
                    session_id = ?session_link.session_id,
                    entity = ?event.entity,
                    error = %err,
                    "發送區域提示封包失敗"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::message::Messages;
    use tokio::sync::mpsc;

    use crate::core::network_bridge::{NetToEcsCommand, SessionId};
    use crate::core::region::{MapBounds, MapFacet, RegionRules};

    fn make_test_registry() -> RegionRegistry {
        let mut registry = RegionRegistry::new();

        let britain_guard = RegionDefinition::new(
            RegionId::new("britain_guard").unwrap(),
            "Britain",
            MapFacet::Trammel,
            RegionKind::GuardZone,
            50,
            vec![MapBounds::new(1300, 1500, 1600, 1800).unwrap()],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .unwrap();

        let covetous = RegionDefinition::new(
            RegionId::new("covetous_dungeon").unwrap(),
            "Covetous",
            MapFacet::Trammel,
            RegionKind::Dungeon,
            60,
            vec![MapBounds::new(5376, 1792, 5631, 2047).unwrap()],
            RegionRules::default_for_kind(RegionKind::Dungeon),
        )
        .unwrap();

        registry.register(britain_guard).unwrap();
        registry.register(covetous).unwrap();
        registry
    }

    fn setup_world() -> (
        World,
        Schedule,
        EcsNetworkBridge,
        mpsc::Receiver<EcsToNetEvent>,
        Entity,
        Entity,
    ) {
        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(make_test_registry()));
        world.init_resource::<Messages<RegionTransitionEvent>>();

        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(16);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (out_tx, out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let sid = SessionId(42);
        let addr = "127.0.0.1:2593".parse().unwrap();
        bridge.register_session(sid, addr, out_tx);

        let player = world
            .spawn((
                Player::default(),
                SessionLink {
                    session_id: sid,
                    player_serial: 0x0000_0001,
                    persistent_entity_id: 1,
                },
            ))
            .id();

        let npc = world.spawn_empty().id();

        let mut schedule = Schedule::default();
        schedule.add_systems(region_notice_system);

        (world, schedule, bridge, out_rx, player, npc)
    }

    fn drain_texts(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode {
                serial, text, name, ..
            }) = ev
            {
                assert_eq!(serial, SYSTEM_SERIAL);
                assert_eq!(name, "System");
                texts.push(text);
            }
        }
        texts
    }

    #[test]
    fn player_crossing_region_boundary_receives_leave_and_enter_notices() {
        let (mut world, mut schedule, bridge, mut out_rx, player, _npc) = setup_world();
        world.insert_resource(bridge);

        world
            .resource_mut::<Messages<RegionTransitionEvent>>()
            .write(RegionTransitionEvent {
                entity: player,
                from_region: Some(RegionId::new("britain_guard").unwrap()),
                to_region: Some(RegionId::new("covetous_dungeon").unwrap()),
            });

        schedule.run(&mut world);

        let texts = drain_texts(&mut out_rx);
        assert_eq!(
            texts,
            vec![
                "You have left the protection of the town guards.".to_string(),
                "You have entered Covetous.".to_string(),
            ]
        );
    }

    #[test]
    fn player_entering_guard_zone_from_none_receives_enter_notice_only() {
        let (mut world, mut schedule, bridge, mut out_rx, player, _npc) = setup_world();
        world.insert_resource(bridge);

        world
            .resource_mut::<Messages<RegionTransitionEvent>>()
            .write(RegionTransitionEvent {
                entity: player,
                from_region: None,
                to_region: Some(RegionId::new("britain_guard").unwrap()),
            });

        schedule.run(&mut world);

        let texts = drain_texts(&mut out_rx);
        assert_eq!(
            texts,
            vec!["You have entered the protection of the town guards.".to_string()]
        );
    }

    #[test]
    fn non_player_entity_does_not_trigger_outbound_notice() {
        let (mut world, mut schedule, bridge, mut out_rx, _player, npc) = setup_world();
        world.insert_resource(bridge);

        world
            .resource_mut::<Messages<RegionTransitionEvent>>()
            .write(RegionTransitionEvent {
                entity: npc,
                from_region: Some(RegionId::new("britain_guard").unwrap()),
                to_region: Some(RegionId::new("covetous_dungeon").unwrap()),
            });

        schedule.run(&mut world);

        let texts = drain_texts(&mut out_rx);
        assert!(texts.is_empty());
    }

    #[test]
    fn same_region_transition_and_unknown_region_are_safely_ignored() {
        let (mut world, mut schedule, bridge, mut out_rx, player, _npc) = setup_world();
        world.insert_resource(bridge);

        {
            let mut writer = world.resource_mut::<Messages<RegionTransitionEvent>>();
            writer.write(RegionTransitionEvent {
                entity: player,
                from_region: Some(RegionId::new("britain_guard").unwrap()),
                to_region: Some(RegionId::new("britain_guard").unwrap()),
            });
            writer.write(RegionTransitionEvent {
                entity: player,
                from_region: Some(RegionId::new("unknown_region").unwrap()),
                to_region: None,
            });
        }

        schedule.run(&mut world);

        let texts = drain_texts(&mut out_rx);
        assert!(texts.is_empty());
    }
}
