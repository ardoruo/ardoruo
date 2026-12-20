//! 製弓（Bowcraft/Fletching）製作選單系統
//!
//! 職責：
//! - 載入 `data/crafting/bowcraft.toml` 至共用製作選單引擎 [`CraftEngine`]。
//! - 維護玩家開啟的製弓選單狀態（[`BowcraftSessions`]）。
//! - 檢核製弓工具（`ITEM_ID_FLETCHER_TOOLS = 0x1022`）並傳送製弓 Craft Gump 至該玩家。

use std::collections::HashMap;

use bevy_ecs::prelude::*;

use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftEngine, CraftError, CraftGumpPayload, CraftGumpState,
};
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::mining::{
    player_holds_item_entity, player_serial_of, player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::tinkering::ITEM_ID_FLETCHER_TOOLS;
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// 製弓系統識別鍵
pub const BOWCRAFT_SYSTEM_KEY: &str = "bowcraft";

/// 製弓工具標籤
pub const BOWCRAFT_TOOL_TAG: &str = "fletcher_tools";

/// 製弓系統專屬 Craft Gump ID（偏移 +13，未與既有製作系統撞位）
pub const BOWCRAFT_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 13;

/// 內嵌預設製弓配方表（`data/crafting/bowcraft.toml`）
pub const DEFAULT_BOWCRAFT_TOML: &str = include_str!("../../../../data/crafting/bowcraft.toml");

/// 判斷物品圖形編號是否為製弓工具（Fletcher's Tools `0x1022`）
pub const fn is_bowcraft_tool_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_FLETCHER_TOOLS
}

/// 註冊製弓配方表至共用 [`CraftEngine`]
pub fn register_bowcraft_system(engine: &mut CraftEngine) -> Result<(), CraftError> {
    engine.register_from_toml(DEFAULT_BOWCRAFT_TOML)
}

/// 建立並註冊好預設製弓配方表的 [`CraftEngine`]
pub fn new_bowcraft_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    register_bowcraft_system(&mut engine)?;
    Ok(engine)
}

/// 玩家目前開啟的製弓 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct BowcraftSessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl BowcraftSessions {
    /// 取得或初始化玩家的製弓選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(BOWCRAFT_SYSTEM_KEY))
    }

    /// 取得玩家現有製弓選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的製弓選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的製弓選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 檢核製弓工具並開啟製弓 Craft Gump 選單
pub fn begin_bowcraft(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
) -> Result<CraftGumpPayload, CraftError> {
    if world.get::<Player>(player).is_none() {
        return Err(CraftError::InventoryFailure("player not found".to_string()));
    }
    let Some(item) = world.get::<Item>(item_entity) else {
        return Err(CraftError::MissingTool(BOWCRAFT_TOOL_TAG.to_string()));
    };
    let is_tool = is_bowcraft_tool_item_id(item.item_id)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == BOWCRAFT_TOOL_TAG);
    if !is_tool {
        return Err(CraftError::MissingTool(BOWCRAFT_TOOL_TAG.to_string()));
    }
    if !player_holds_item_entity(world, player, item_entity) {
        return Err(CraftError::MissingTool(BOWCRAFT_TOOL_TAG.to_string()));
    }

    let engine = new_bowcraft_craft_engine()?;
    if !world.contains_resource::<BowcraftSessions>() {
        world.init_resource::<BowcraftSessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<BowcraftSessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = BOWCRAFT_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::BowcraftFletching))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    let session_id = player_session_id(world, player);
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

fn send_craft_gump_packet(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    payload: &CraftGumpPayload,
) {
    let Some(sid) = session_id else {
        return;
    };
    let serial = player_serial_of(world, player, sid).unwrap_or(0);
    send_packet(
        world,
        sid,
        UoPacket::GenericGump {
            serial,
            gump_id: payload.gump_id,
            x: payload.x,
            y: payload.y,
            layout: payload.layout.clone(),
            text_lines: payload.texts.clone(),
        },
    );
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use tokio::sync::mpsc;

    use super::*;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::ItemLocation;
    use crate::core::network_bridge::{
        EcsNetworkBridge, EcsToNetEvent, SessionLink, create_network_bridge,
    };

    const TEST_PLAYER_SERIAL: u32 = 0x0000_4201;
    const TEST_SESSION_ID: SessionId = SessionId(42);

    fn setup_world_with_fletcher() -> (World, Entity, mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        let (_net_sender, net_bridge) = create_network_bridge(16, 32);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let mut player_comp = Player::new("acc_fletcher", "ArdorFletcher", TEST_PLAYER_SERIAL);
        player_comp.player_id = TEST_PLAYER_SERIAL;

        let player = world
            .spawn((
                player_comp,
                SessionLink {
                    session_id: TEST_SESSION_ID,
                    player_serial: TEST_PLAYER_SERIAL,
                    persistent_entity_id: u64::from(TEST_PLAYER_SERIAL),
                },
            ))
            .id();

        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player, TEST_PLAYER_SERIAL);

        let (tx, rx) = mpsc::channel(16);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
            bridge.register_session(TEST_SESSION_ID, addr, tx);
            bridge.bind_player_entity(
                TEST_SESSION_ID,
                player,
                "acc_fletcher".to_string(),
                "ArdorFletcher".to_string(),
                TEST_PLAYER_SERIAL,
                u64::from(TEST_PLAYER_SERIAL),
            );
        }

        (world, player, rx)
    }

    fn collect_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = evt {
                out.push(pkt);
            }
        }
        out
    }

    #[test]
    fn register_bowcraft_system_contains_yumi_recipe() {
        let engine = new_bowcraft_craft_engine().expect("bowcraft toml should register");
        let system = engine
            .get_system(BOWCRAFT_SYSTEM_KEY)
            .expect("bowcraft system should be registered");
        assert!(
            system
                .categories
                .iter()
                .flat_map(|cat| cat.recipes.iter())
                .any(|recipe| recipe.id == "yumi"),
            "bowcraft recipes should include yumi"
        );
    }

    #[test]
    fn is_bowcraft_tool_item_id_matches_only_fletcher_tools() {
        assert!(is_bowcraft_tool_item_id(0x1022));
        assert!(is_bowcraft_tool_item_id(ITEM_ID_FLETCHER_TOOLS));
        assert!(!is_bowcraft_tool_item_id(0x0000));
        assert!(!is_bowcraft_tool_item_id(0x1028));
        assert!(!is_bowcraft_tool_item_id(0x13E3));
        assert!(!is_bowcraft_tool_item_id(0x27A5));
    }

    #[test]
    fn begin_bowcraft_rejects_missing_or_non_tool_items() {
        let (mut world, player, mut rx) = setup_world_with_fletcher();

        // 無 Item 元件的實體
        let empty_entity = world.spawn_empty().id();
        assert!(begin_bowcraft(&mut world, player, empty_entity).is_err());

        // 非製弓工具物品
        let non_tool = world
            .spawn((
                Item::new(0x13E3, "Smith Hammer"),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        assert!(begin_bowcraft(&mut world, player, non_tool).is_err());

        // 未持有於玩家身上的製弓工具
        let unheld_tool = world
            .spawn((Item::new(ITEM_ID_FLETCHER_TOOLS, "Fletcher's Tools"),))
            .id();
        assert!(begin_bowcraft(&mut world, player, unheld_tool).is_err());

        assert!(collect_packets(&mut rx).is_empty());
    }

    #[test]
    fn begin_bowcraft_succeeds_and_sends_generic_gump_to_player() {
        let (mut world, player, mut rx) = setup_world_with_fletcher();
        let tool = world
            .spawn((
                Item::new(ITEM_ID_FLETCHER_TOOLS, "Fletcher's Tools"),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let payload = begin_bowcraft(&mut world, player, tool)
            .expect("holding fletcher tools should open bowcraft craft gump");

        assert_eq!(BOWCRAFT_GUMP_ID, CRAFT_GUMP_ID_BASE + 13);
        assert_eq!(payload.gump_id, BOWCRAFT_GUMP_ID);

        let session_state = world
            .resource::<BowcraftSessions>()
            .get(player)
            .expect("BowcraftSessions should record player state");
        assert_eq!(session_state.gump_id, BOWCRAFT_GUMP_ID);

        let packets = collect_packets(&mut rx);
        assert!(
            packets.iter().any(|pkt| matches!(
                pkt,
                UoPacket::GenericGump { serial, gump_id, .. }
                    if *serial == TEST_PLAYER_SERIAL && *gump_id == BOWCRAFT_GUMP_ID
            )),
            "expected GenericGump for player 0x{TEST_PLAYER_SERIAL:08X} with gump_id 0x{BOWCRAFT_GUMP_ID:08X}"
        );
    }
}
