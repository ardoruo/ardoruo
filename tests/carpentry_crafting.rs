//! T-03-32 木工（Carpentry）製作配方、工具檢核與木料消耗整合測試

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::*;
use glam::Vec3;

use ardor_uo::core::crafting::{
    BUTTON_CATEGORY_BASE, BUTTON_CLOSE, BUTTON_MAKE_LAST, BUTTON_MATERIAL_BASE, BUTTON_RECIPE_BASE,
    CraftError, CraftOutcome, CraftQuality, CraftRoll,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::carpentry::{
    CARPENTRY_GUMP_ID, CarpentryConfig, CarpentryError, CarpentrySessions, ITEM_ID_BOARD,
    ITEM_ID_CLOTH, begin_carpentry, convert_logs_to_boards, craft_carpentry_by_recipe,
    handle_carpentry_gump_response_with_roll, new_carpentry_craft_engine,
};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::item::{ArmorStats, WeaponStats};
use ardor_uo::core::ecs::systems::mining::ITEM_ID_INGOT;
use ardor_uo::core::ecs::systems::skill::lumberjacking::ITEM_ID_LOG;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, SessionId, SessionLink, create_network_bridge,
};
use ardor_uo::network::codec::UoPacket;

fn setup_carpentry_world() -> World {
    let (_net_sender, net_bridge) = create_network_bridge(64, 64);
    let mut world = World::new();
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<CarpentryConfig>();
    world.init_resource::<CarpentrySessions>();
    world
}

fn spawn_carpenter(
    world: &mut World,
    name: &str,
    serial: u32,
    session_id: SessionId,
    carpentry_skill: f32,
) -> (Entity, tokio::sync::mpsc::Receiver<EcsToNetEvent>) {
    let mut skills = SkillSet::new();
    let mut carp = Skill::new(SkillId::Carpentry, "Carpentry");
    carp.value = carpentry_skill;
    skills.add_skill(carp);

    let (out_tx, out_rx) = tokio::sync::mpsc::channel(64);
    if let Some(mut bridge) =
        world.get_resource_mut::<ardor_uo::core::network_bridge::EcsNetworkBridge>()
    {
        bridge.register_session(
            session_id,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593),
            out_tx,
        );
    }

    let backpack = world.spawn(Container::default()).id();
    let entity = world
        .spawn((
            Player::new("acc_carp", name, serial),
            Mobile::default(),
            Transform::new(Vec3::ZERO, 0, 0),
            Inventory::new(125, 400),
            PlayerEquipment {
                backpack_entity: Some(backpack),
                ..Default::default()
            },
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            skills,
        ))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        let _ = mapping.register_entity_with_serial(entity, serial);
        let _ = mapping.register_entity_with_serial(backpack, serial + 1000);
    }
    (entity, out_rx)
}

fn give_backpack_item(
    world: &mut World,
    player: Entity,
    item_id: u16,
    name: &str,
    amount: u16,
    color: u16,
    stackable: bool,
) -> Entity {
    let mut item = Item::new(item_id, name);
    item.amount = amount;
    item.color = color;
    item.weight = amount;
    item.stackable = stackable;
    item.movable = true;
    let entity = world
        .spawn((item, ItemLocation::Backpack { owner: player }))
        .id();
    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        let _ = inv.add_item(entity, amount);
    }
    entity
}

fn count_backpack_items(world: &mut World, player: Entity, item_id: u16, hue: Option<u16>) -> u32 {
    let mut total = 0u32;
    let mut query = world.query::<(&Item, &ItemLocation)>();
    for (item, loc) in query.iter(world) {
        if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
            && item.item_id == item_id
            && hue.is_none_or(|h| item.color == h)
        {
            total += u32::from(item.amount);
        }
    }
    total
}

fn find_backpack_items_by_id(
    world: &mut World,
    player: Entity,
    item_id: u16,
) -> Vec<(Entity, Item)> {
    let mut results = Vec::new();
    let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
    for (entity, item, loc) in query.iter(world) {
        if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
            && item.item_id == item_id
        {
            results.push((entity, item.clone()));
        }
    }
    results
}

#[test]
fn carpentry_recipe_registry_covers_furniture_containers_weapons_and_shields() {
    let engine = new_carpentry_craft_engine().expect("應能註冊 carpentry.toml 至共用 CraftEngine");
    let sys = engine
        .get_system("carpentry")
        .expect("CraftEngine 應包含 carpentry 系統");

    assert_eq!(sys.skill_name, "Carpentry");
    assert_eq!(sys.materials.len(), 7);

    let category_keys: Vec<&str> = sys.categories.iter().map(|c| c.key.as_str()).collect();
    assert!(category_keys.contains(&"furniture"));
    assert!(category_keys.contains(&"containers"));
    assert!(category_keys.contains(&"weapons_and_shields"));
    assert!(category_keys.contains(&"instruments"));
    assert!(category_keys.contains(&"cooperage"));
}

#[test]
fn begin_carpentry_requires_usable_tool_and_sends_craft_gump() {
    let mut world = setup_carpentry_world();
    let (player, mut rx) = spawn_carpenter(&mut world, "SawMaster", 0x0101, SessionId(11), 80.0);

    // 未持有有效木工工具應拒絕
    let invalid_tool = give_backpack_item(&mut world, player, ITEM_ID_CLOTH, "Cloth", 1, 0, true);
    assert_eq!(
        begin_carpentry(&mut world, player, invalid_tool),
        Err(CarpentryError::NotACarpentryTool)
    );

    // 損壞（耐久度 0）的工具應拒絕
    let broken_saw = give_backpack_item(&mut world, player, 0x1034, "Broken Saw", 1, 0, false);
    if let Some(mut item) = world.get_mut::<Item>(broken_saw) {
        item.durability = 0;
    }
    assert_eq!(
        begin_carpentry(&mut world, player, broken_saw),
        Err(CarpentryError::ToolBroken)
    );

    // 持有正常鋸子應開啟選單並送出 GenericGump 封包
    let saw = give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false);
    let payload = begin_carpentry(&mut world, player, saw).expect("持有木工鋸子應成功開啟選單");
    assert_eq!(payload.gump_id, CARPENTRY_GUMP_ID);
    assert!(payload.texts.iter().any(|t| t.contains("Carpentry")));

    let mut saw_gump_packet = false;
    while let Ok(evt) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::GenericGump { gump_id, .. }) = evt
            && gump_id == CARPENTRY_GUMP_ID
        {
            saw_gump_packet = true;
        }
    }
    assert!(saw_gump_packet, "應下發木工 GenericGump 封包");
}

#[test]
fn convert_logs_to_boards_preserves_wood_hue_and_consumes_logs() {
    let mut world = setup_carpentry_world();
    let (player, _rx) = spawn_carpenter(&mut world, "Logger", 0x0102, SessionId(12), 70.0);
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false);

    // 橡木原木（Hue = 2010）
    let oak_logs = give_backpack_item(&mut world, player, ITEM_ID_LOG, "Oak Log", 10, 2010, true);
    let board_entity = convert_logs_to_boards(&mut world, player, oak_logs, 6)
        .expect("持有木工工具時應能將原木轉換為木板");

    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_LOG, Some(2010)),
        4
    );
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(2010)),
        6
    );

    let board_item = world.get::<Item>(board_entity).expect("木板實體應存在");
    assert_eq!(board_item.item_id, ITEM_ID_BOARD);
    assert_eq!(board_item.color, 2010);
    assert_eq!(board_item.amount, 6);
}

#[test]
fn craft_carpentry_consumes_boards_and_auxiliaries_and_inherits_wood_properties() {
    let mut world = setup_carpentry_world();
    let (player, _rx) = spawn_carpenter(&mut world, "MasterCarp", 0x0103, SessionId(13), 100.0);
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false);

    // 放置 35 塊橡木木板（materials[1] = oak, hue = 2010）與 5 塊鐵錠
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Oak Board",
        35,
        2010,
        true,
    );
    give_backpack_item(&mut world, player, ITEM_ID_INGOT, "Iron Ingot", 5, 0, true);

    // 1. 製作高品質橡木製寶箱（需要 20 oak_board + 2 iron_ingot）
    let outcome = craft_carpentry_by_recipe(
        &mut world,
        player,
        "wooden_chest",
        1,
        CraftRoll::new(0.05, 0.01),
    )
    .expect("木料與輔料充足且技能達標應成功製作木製寶箱");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.quality, CraftQuality::Exceptional);
            assert_eq!(item.hue, 2010);
            assert!(item.maker_mark.is_some());
        }
        CraftOutcome::Failed { .. } => panic!("預期應製作成功"),
    }

    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(2010)),
        15
    );
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_INGOT, None),
        3
    );

    let chests = find_backpack_items_by_id(&mut world, player, 0x0E42);
    assert_eq!(chests.len(), 1);
    assert_eq!(chests[0].1.color, 2010);
    assert_eq!(chests[0].1.quality, 1);
    assert!(
        world.get::<Container>(chests[0].0).is_some(),
        "木製寶箱應具備 Container 組件"
    );

    // 2. 製作橡木木盾（需要 9 oak_board），驗證 ArmorStats 與盾牌圖形 ID
    let shield_outcome = craft_carpentry_by_recipe(
        &mut world,
        player,
        "wooden_shield",
        1,
        CraftRoll::new(0.1, 0.99),
    )
    .expect("製作木盾應成功");
    assert!(matches!(shield_outcome, CraftOutcome::Success { .. }));
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(2010)),
        6
    );

    let shields = find_backpack_items_by_id(&mut world, player, 0x1B7A);
    assert_eq!(shields.len(), 1);
    assert_eq!(shields[0].1.color, 2010);
    let armor = world
        .get::<ArmorStats>(shields[0].0)
        .expect("木盾應具備 ArmorStats");
    assert!(
        armor.physical_resistance >= 10,
        "基礎防禦 8 + 橡木加成 2 應 >= 10"
    );

    // 3. 製作普通木四分棍（使用直接原木折算模式：給予 6 根普通原木 Hue=0，不給木板）
    give_backpack_item(&mut world, player, ITEM_ID_LOG, "Regular Log", 6, 0, true);
    let staff_outcome = craft_carpentry_by_recipe(
        &mut world,
        player,
        "quarter_staff",
        0,
        CraftRoll::new(0.1, 0.99),
    )
    .expect("允許原木折算時應可直接消耗原木製作四分棍");
    assert!(matches!(staff_outcome, CraftOutcome::Success { .. }));
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_LOG, Some(0)),
        0
    );

    let staves = find_backpack_items_by_id(&mut world, player, 0x0E89);
    assert_eq!(staves.len(), 1);
    assert!(
        world.get::<WeaponStats>(staves[0].0).is_some(),
        "四分棍應具備 WeaponStats"
    );
}

#[test]
fn craft_carpentry_rejects_insufficient_materials_skill_or_tool_without_consuming() {
    let mut world = setup_carpentry_world();
    let (apprentice, _rx) = spawn_carpenter(&mut world, "Apprentice", 0x0104, SessionId(14), 10.0);

    // 放入 10 塊普通木板與 1 塊鐵錠，但尚未給予工具
    give_backpack_item(
        &mut world,
        apprentice,
        ITEM_ID_BOARD,
        "Regular Board",
        10,
        0,
        true,
    );
    give_backpack_item(
        &mut world,
        apprentice,
        ITEM_ID_INGOT,
        "Iron Ingot",
        1,
        0,
        true,
    );

    // 1. 缺少工具 -> 拒絕且不扣材料
    let no_tool_err = craft_carpentry_by_recipe(
        &mut world,
        apprentice,
        "wooden_chair",
        0,
        CraftRoll::new(0.0, 0.5),
    )
    .expect_err("缺少木工工具應拒絕製作");
    assert_eq!(no_tool_err, CarpentryError::ToolNotFound);
    assert_eq!(
        count_backpack_items(&mut world, apprentice, ITEM_ID_BOARD, Some(0)),
        10
    );

    // 給予可消耗耐久的工具
    let saw = give_backpack_item(&mut world, apprentice, 0x1034, "Saw", 1, 0, false);
    if let Some(mut item) = world.get_mut::<Item>(saw) {
        item.breakable = true;
        item.durability = 20;
    }

    // 2. 技能不足（10.0 < 68.0 wooden_chest）-> 拒絕且不扣木板、鐵錠或工具耐久
    let low_skill_err = craft_carpentry_by_recipe(
        &mut world,
        apprentice,
        "wooden_chest",
        0,
        CraftRoll::new(0.0, 0.5),
    )
    .expect_err("技能不足應拒絕製作");
    assert!(matches!(
        low_skill_err,
        CarpentryError::Craft(CraftError::InsufficientSkill { .. })
    ));
    assert_eq!(
        count_backpack_items(&mut world, apprentice, ITEM_ID_BOARD, Some(0)),
        10
    );
    assert_eq!(
        count_backpack_items(&mut world, apprentice, ITEM_ID_INGOT, None),
        1
    );
    assert_eq!(world.get::<Item>(saw).unwrap().durability, 20);

    // 3. 材料不足（只有 10 塊木板，需要 17 塊做 writing_table；提高技能測試純材料不足）
    if let Some(mut skills) = world.get_mut::<SkillSet>(apprentice) {
        skills.get_skill_mut(SkillId::Carpentry).unwrap().value = 90.0;
    }
    let low_mat_err = craft_carpentry_by_recipe(
        &mut world,
        apprentice,
        "writing_table",
        0,
        CraftRoll::new(0.0, 0.5),
    )
    .expect_err("木料不足應拒絕製作");
    assert!(matches!(
        low_mat_err,
        CarpentryError::Craft(CraftError::InsufficientMaterials { .. })
    ));
    assert_eq!(
        count_backpack_items(&mut world, apprentice, ITEM_ID_BOARD, Some(0)),
        10
    );
    assert_eq!(world.get::<Item>(saw).unwrap().durability, 20);
}

#[test]
fn craft_carpentry_failure_retains_half_materials_and_gump_flow_works() {
    let mut world = setup_carpentry_world();
    let (player, _rx) = spawn_carpenter(&mut world, "Journeyman", 0x0105, SessionId(15), 20.0);
    let saw = give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false);
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Regular Board",
        16,
        0,
        true,
    );

    begin_carpentry(&mut world, player, saw).expect("開啟木工選單應成功");

    // 選擇分類 0 (furniture)，材質 0 (regular)，嘗試製作配方 0 (wooden_chair，需 8 板) 且骰失敗
    handle_carpentry_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_CATEGORY_BASE,
        CraftRoll::new(0.0, 0.5),
    )
    .expect("切換分類應成功");
    handle_carpentry_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_MATERIAL_BASE,
        CraftRoll::new(0.0, 0.5),
    )
    .expect("切換材質應成功");

    let fail_res = handle_carpentry_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_RECIPE_BASE,
        CraftRoll::new(0.99, 0.99),
    )
    .expect("製作失敗應回傳 Failed outcome 而非系統錯誤")
    .expect("應產生 CraftOutcome");
    assert!(matches!(fail_res, CraftOutcome::Failed { .. }));
    // failure_retain_ratio = 0.5 -> 8 塊保留 4 塊、扣除 4 塊 -> 剩 12 塊
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(0)),
        12
    );

    // 點擊 MakeLast 重製木椅並成功
    let success_res = handle_carpentry_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_MAKE_LAST,
        CraftRoll::new(0.01, 0.99),
    )
    .expect("MakeLast 應成功")
    .expect("應產生 CraftOutcome");
    assert!(matches!(success_res, CraftOutcome::Success { .. }));
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(0)),
        4
    );
    assert_eq!(
        find_backpack_items_by_id(&mut world, player, 0x0B4F).len(),
        1
    );

    // 關閉選單
    let closed = handle_carpentry_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_CLOSE,
        CraftRoll::new(0.0, 0.0),
    )
    .expect("關閉選單應成功");
    assert!(closed.is_none());
    assert!(world.resource::<CarpentrySessions>().get(player).is_none());
}
