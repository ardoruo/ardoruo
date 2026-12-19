//! 烹飪（Cooking）製作選單與成品產出系統
//!
//! 職責：
//! - 呼叫 [`CraftEngine::register_cooking`] 載入 `data/crafting/cooking.toml` 至共用製作選單引擎。
//! - 維護玩家開啟的烹飪選單狀態（[`CookingSessions`]）。
//! - 處理來自 `0xB1 GumpResponse` 的烹飪選單按鈕回應並透過 [`EcsCraftActorContext`] 執行材料扣減與成品產出。
//!
//! Changelog:
//! - 初版接線：烹飪不需要工具檢核與 Gump 重送，故 `handle_cooking_gump_response` 省略工具檢核與重送 Gump 步驟。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use rand::Rng;

use crate::core::crafting::{
    COOKING_SYSTEM_KEY, CRAFT_GUMP_ID_BASE, CraftEngine, CraftError, CraftGumpAction,
    CraftGumpPayload, CraftGumpState, CraftOutcome, CraftRoll,
};
use crate::core::crafting_ecs::EcsCraftActorContext;
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::mining::{
    player_holds_item_entity, player_serial_of, player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// 烹飪系統專屬 Craft Gump ID。
/// 刻意不用 `SkillId::Cooking` 右鍵映射的 `3006013`（context_menu.rs），
/// 避免 `0xB1 GumpResponse` 路由與腳本右鍵選單互相遮蔽。
pub const COOKING_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 10;

/// 建立並註冊好預設烹飪配方表的 [`CraftEngine`]
pub fn new_cooking_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_cooking()?;
    Ok(engine)
}

/// 玩家目前開啟的烹飪 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct CookingSessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl CookingSessions {
    /// 取得或初始化玩家的烹飪選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(COOKING_SYSTEM_KEY))
    }

    /// 取得玩家現有烹飪選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的烹飪選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的烹飪選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 檢核烹飪工具並開啟烹飪 Craft Gump 選單
pub fn begin_cooking(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, CraftError> {
    if world.get::<Player>(player).is_none() {
        return Err(CraftError::InventoryFailure("player not found".to_string()));
    }
    if world.get::<Item>(tool_entity).is_none() {
        return Err(CraftError::MissingTool("skillet".to_string()));
    }
    if !world
        .get::<Tag>(tool_entity)
        .is_some_and(|tag| tag.0 == "skillet")
    {
        return Err(CraftError::MissingTool("skillet".to_string()));
    }
    if !player_holds_item_entity(world, player, tool_entity) {
        return Err(CraftError::MissingTool("skillet".to_string()));
    }

    let engine = new_cooking_craft_engine()?;
    if !world.contains_resource::<CookingSessions>() {
        world.init_resource::<CookingSessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<CookingSessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = COOKING_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Cooking))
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

/// 處理來自 `0xB1 GumpResponse` 的烹飪選單按鈕回應（使用隨機骰值）
pub fn handle_cooking_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, CraftError> {
    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<CookingSessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<CookingSessions>() {
        world.init_resource::<CookingSessions>();
    }
    let mut state = world
        .resource_mut::<CookingSessions>()
        .get_or_init(player)
        .clone();

    let engine = new_cooking_craft_engine()?;
    let recipe_to_craft = match action {
        CraftGumpAction::SelectCategory(cat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && cat_idx < sys.categories.len()
            {
                state.selected_category = cat_idx;
            }
            None
        }
        CraftGumpAction::SelectMaterial(mat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && mat_idx < sys.materials.len()
            {
                state.selected_material = mat_idx;
            }
            None
        }
        CraftGumpAction::CraftRecipe(rec_idx) => {
            let recipe_id = engine
                .get_system(&state.system_key)
                .and_then(|sys| sys.categories.get(state.selected_category))
                .and_then(|cat| cat.recipes.get(rec_idx))
                .map(|r| r.id.clone())
                .ok_or_else(|| CraftError::RecipeNotFound(format!("index:{rec_idx}")))?;
            Some(recipe_id)
        }
        CraftGumpAction::MakeLast => {
            let recipe_id = state
                .last_recipe_id
                .clone()
                .ok_or(CraftError::NoLastRecipe)?;
            Some(recipe_id)
        }
        CraftGumpAction::Close | CraftGumpAction::Unknown(_) => None,
    };

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        state.last_recipe_id = Some(recipe_id.clone());
        let mut rng = rand::thread_rng();
        let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
        let mut ctx = EcsCraftActorContext::new(world, player);
        Some(engine.craft_by_recipe_id(&mut state, &mut ctx, &recipe_id, roll)?)
    } else {
        None
    };

    world
        .resource_mut::<CookingSessions>()
        .insert(player, state);

    Ok(outcome)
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

    const TEST_PLAYER_SERIAL: u32 = 0x0000_4101;
    const TEST_SESSION_ID: SessionId = SessionId(41);

    fn setup_world_with_cook() -> (World, Entity, mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        let (_net_sender, net_bridge) = create_network_bridge(16, 32);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let mut player_comp = Player::new("acc_cook", "ArdorCook", TEST_PLAYER_SERIAL);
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
                "acc_cook".to_string(),
                "ArdorCook".to_string(),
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

    fn has_generic_gump(packets: &[UoPacket]) -> bool {
        packets
            .iter()
            .any(|pkt| matches!(pkt, UoPacket::GenericGump { .. }))
    }

    #[test]
    fn begin_cooking_succeeds_and_sends_generic_gump_to_player() {
        let (mut world, player, mut rx) = setup_world_with_cook();
        let skillet = world
            .spawn((
                Item::new(0x097F, "Skillet"),
                Tag("skillet".to_string()),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let payload = begin_cooking(&mut world, player, skillet)
            .expect("holding a skillet should open cooking craft gump");

        assert_eq!(COOKING_GUMP_ID, CRAFT_GUMP_ID_BASE + 10);
        assert_eq!(payload.gump_id, COOKING_GUMP_ID);

        let session_state = world
            .resource::<CookingSessions>()
            .get(player)
            .expect("CookingSessions should record player state");
        assert_eq!(session_state.gump_id, COOKING_GUMP_ID);

        let packets = collect_packets(&mut rx);
        let gump_sent = packets.iter().any(|pkt| {
            matches!(
                pkt,
                UoPacket::GenericGump {
                    serial,
                    gump_id,
                    ..
                } if *serial == TEST_PLAYER_SERIAL && *gump_id == COOKING_GUMP_ID
            )
        });
        assert!(
            gump_sent,
            "expected GenericGump for player 0x{TEST_PLAYER_SERIAL:08X} with gump_id 0x{COOKING_GUMP_ID:08X}, received {} packets",
            packets.len()
        );
    }

    #[test]
    fn begin_cooking_rejects_missing_player_without_sending_gump() {
        let (mut world, player, mut rx) = setup_world_with_cook();
        let skillet = world
            .spawn((
                Item::new(0x097F, "Skillet"),
                Tag("skillet".to_string()),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        assert!(world.despawn(player));

        let err = begin_cooking(&mut world, player, skillet)
            .expect_err("missing player must return CraftError");
        assert!(
            matches!(err, CraftError::InventoryFailure(_)),
            "expected CraftError::InventoryFailure, got {err:?}"
        );

        let packets = collect_packets(&mut rx);
        assert!(
            !has_generic_gump(&packets),
            "must not send GenericGump when player is missing, received {} packets",
            packets.len()
        );
    }

    #[test]
    fn begin_cooking_rejects_non_skillet_tool_without_sending_gump() {
        let (mut world, player, mut rx) = setup_world_with_cook();
        let non_skillet = world
            .spawn((
                Item::new(0x13E3, "Smith's Hammer"),
                Tag("smith_hammer".to_string()),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let err = begin_cooking(&mut world, player, non_skillet)
            .expect_err("non-skillet tool must return CraftError");
        assert!(
            matches!(err, CraftError::MissingTool(ref tool) if tool == "skillet"),
            "expected CraftError::MissingTool(\"skillet\"), got {err:?}"
        );

        let packets = collect_packets(&mut rx);
        assert!(
            !has_generic_gump(&packets),
            "must not send GenericGump for non-skillet tool, received {} packets",
            packets.len()
        );
    }

    #[test]
    fn begin_cooking_rejects_unheld_skillet_without_sending_gump() {
        let (mut world, player, mut rx) = setup_world_with_cook();
        let unheld_skillet = world
            .spawn((Item::new(0x097F, "Skillet"), Tag("skillet".to_string())))
            .id();

        let err = begin_cooking(&mut world, player, unheld_skillet)
            .expect_err("unheld skillet must return CraftError");
        assert!(
            matches!(err, CraftError::MissingTool(ref tool) if tool == "skillet"),
            "expected CraftError::MissingTool(\"skillet\"), got {err:?}"
        );

        let packets = collect_packets(&mut rx);
        assert!(
            !has_generic_gump(&packets),
            "must not send GenericGump when skillet is not held, received {} packets",
            packets.len()
        );
    }
}
