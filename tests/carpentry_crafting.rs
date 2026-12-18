//! T-03-32 木工（Carpentry）製作配方、工具檢核與木料消耗整合測試

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::*;
use glam::Vec3;

use ardor_uo::core::crafting::{
    BUTTON_CATEGORY_BASE, BUTTON_CLOSE, BUTTON_MAKE_LAST, BUTTON_MATERIAL_BASE, BUTTON_RECIPE_BASE,
    CraftError, CraftOutcome, CraftQuality, CraftRoll, CraftedItemOutput,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::carpentry::{
    CARPENTRY_GUMP_ID, CarpentryConfig, CarpentryError, CarpentrySessions,
    DEFAULT_CARPENTRY_ITEM_WEIGHT, ITEM_ID_BOARD, ITEM_ID_CLOTH, begin_carpentry,
    convert_logs_to_boards, craft_carpentry_by_recipe, handle_carpentry_gump_response_with_roll,
    new_carpentry_craft_engine, resolve_carpentry_item_spec,
};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::item::{ArmorStats, ItemData, ItemType, WeaponStats};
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
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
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
    durability: Option<u16>,
) -> Entity {
    let mut item = Item::new(item_id, name);
    item.amount = amount;
    item.color = color;
    item.weight = amount;
    item.stackable = stackable;
    item.movable = true;
    if let Some(dur) = durability {
        item.durability = dur;
        item.max_durability = dur;
    }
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
    assert!(category_keys.contains(&"tools"));

    let expected_woods = [
        ("regular", 0.0_f32, 0_u16),
        ("oak", 65.0, 2010),
        ("ash", 80.0, 1191),
        ("yew", 95.0, 1192),
        ("heartwood", 100.0, 1193),
        ("bloodwood", 100.0, 1194),
        ("frostwood", 100.0, 1151),
    ];
    for (idx, (key, min_skill, hue)) in expected_woods.iter().enumerate() {
        let mat = &sys.materials[idx];
        assert_eq!(mat.key, *key);
        assert_eq!(mat.min_skill, *min_skill);
        assert_eq!(mat.hue, *hue);
    }
}

#[test]
fn begin_carpentry_requires_usable_tool_and_sends_craft_gump() {
    let mut world = setup_carpentry_world();
    let (player, mut rx) = spawn_carpenter(&mut world, "SawMaster", 0x0101, SessionId(11), 80.0);

    // 未持有有效木工工具應拒絕
    let invalid_tool =
        give_backpack_item(&mut world, player, ITEM_ID_CLOTH, "Cloth", 1, 0, true, None);
    assert_eq!(
        begin_carpentry(&mut world, player, invalid_tool),
        Err(CarpentryError::NotACarpentryTool)
    );

    // 損壞（耐久度 0）的工具應拒絕
    let broken_saw =
        give_backpack_item(&mut world, player, 0x1034, "Broken Saw", 1, 0, false, Some(50));
    if let Some(mut item) = world.get_mut::<Item>(broken_saw) {
        // 顯式將初始耐久度 50 歸零，模擬已損壞工具以驗證 begin_carpentry 拒絕邏輯（避免與上方預設值混用）
        item.durability = 0;
    }
    assert_eq!(
        begin_carpentry(&mut world, player, broken_saw),
        Err(CarpentryError::ToolBroken)
    );

    // 持有正常鋸子應開啟選單並送出 GenericGump 封包
    let saw = give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));
    assert_eq!(world.get::<Item>(saw).unwrap().durability, 50);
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
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));

    // 橡木原木（Hue = 2010）
    let oak_logs =
        give_backpack_item(&mut world, player, ITEM_ID_LOG, "Oak Log", 10, 2010, true, None);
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
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));

    // 放置 35 塊橡木木板（materials[1] = oak, hue = 2010）與 5 塊鐵錠
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Oak Board",
        35,
        2010,
        true,
        None,
    );
    give_backpack_item(&mut world, player, ITEM_ID_INGOT, "Iron Ingot", 5, 0, true, None);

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
    give_backpack_item(&mut world, player, ITEM_ID_LOG, "Regular Log", 6, 0, true, None);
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
        None,
    );
    give_backpack_item(
        &mut world,
        apprentice,
        ITEM_ID_INGOT,
        "Iron Ingot",
        1,
        0,
        true,
        None,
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
    let saw = give_backpack_item(&mut world, apprentice, 0x1034, "Saw", 1, 0, false, Some(50));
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
    let saw = give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Regular Board",
        16,
        0,
        true,
        None,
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

#[test]
fn craft_carpentry_tools_category_consumes_boards_and_auxiliaries() {
    let engine = new_carpentry_craft_engine().expect("應能載入 carpentry.toml");
    let sys = engine.get_system("carpentry").expect("應包含 carpentry 系統");
    let tools_cat = sys
        .categories
        .iter()
        .find(|c| c.key == "tools")
        .expect("應包含 tools 分類");
    assert!(tools_cat.recipes.iter().any(|r| r.id == "saw"));
    assert!(tools_cat.recipes.iter().any(|r| r.id == "fishing_pole"));

    let mut world = setup_carpentry_world();
    let (player, _rx) = spawn_carpenter(&mut world, "ToolMaker", 0x0106, SessionId(16), 80.0);
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));

    // 1. 製作 saw（普通木板 x2 + 鐵錠 x4）
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Regular Board",
        5,
        0,
        true,
        None,
    );
    give_backpack_item(&mut world, player, ITEM_ID_INGOT, "Iron Ingot", 6, 0, true, None);

    let saw_outcome = craft_carpentry_by_recipe(
        &mut world,
        player,
        "saw",
        0,
        CraftRoll::new(0.05, 0.99),
    )
    .expect("材料與技能達標應成功製作木工鋸");
    assert!(matches!(saw_outcome, CraftOutcome::Success { .. }));
    let crafted_saws = find_backpack_items_by_id(&mut world, player, 0x1034);
    assert_eq!(crafted_saws.len(), 2, "應包含初始鋸子與新製成的木工鋸");
    let crafted_saw_entity = crafted_saws
        .iter()
        .find(|(_, item)| item.name == "木工鋸 (Saw)")
        .map(|(entity, _)| *entity)
        .expect("應產出名為 木工鋸 (Saw) 的成品");
    assert_eq!(
        world
            .get::<ItemData>(crafted_saw_entity)
            .expect("成品應附加 ItemData")
            .item_type,
        ItemType::Misc
    );
    let remaining_regular_boards: u32 = find_backpack_items_by_id(&mut world, player, ITEM_ID_BOARD)
        .into_iter()
        .filter(|(_, item)| item.stackable && item.color == 0)
        .map(|(_, item)| u32::from(item.amount))
        .sum();
    assert_eq!(remaining_regular_boards, 3);
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_INGOT, None),
        2
    );

    // 2. 使用橡木板（hue = 2010）製作 fishing_pole（橡木板 x5 + 布匹 x5）
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Oak Board",
        7,
        2010,
        true,
        None,
    );
    give_backpack_item(&mut world, player, ITEM_ID_CLOTH, "Cloth", 6, 0, true, None);

    let pole_outcome = craft_carpentry_by_recipe(
        &mut world,
        player,
        "fishing_pole",
        1,
        CraftRoll::new(0.05, 0.99),
    )
    .expect("橡木與布匹充足應成功製作釣魚竿");
    match pole_outcome {
        CraftOutcome::Success { item, .. } => assert_eq!(item.hue, 2010),
        CraftOutcome::Failed { .. } => panic!("預期釣魚竿製作應成功"),
    }
    let crafted_poles = find_backpack_items_by_id(&mut world, player, 0x0DC0);
    assert_eq!(crafted_poles.len(), 1, "釣魚竿應以 item_id 0x0DC0 產出");
    assert_eq!(crafted_poles[0].1.color, 2010);
    assert_eq!(
        world
            .get::<ItemData>(crafted_poles[0].0)
            .expect("釣魚竿應附加 ItemData")
            .item_type,
        ItemType::Misc
    );
    let remaining_oak_boards: u32 = find_backpack_items_by_id(&mut world, player, ITEM_ID_BOARD)
        .into_iter()
        .filter(|(_, item)| item.stackable && item.color == 2010)
        .map(|(_, item)| u32::from(item.amount))
        .sum();
    assert_eq!(remaining_oak_boards, 2);
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_CLOTH, Some(0)),
        1
    );
}

#[test]
fn craft_carpentry_tools_and_wood_tier_skill_boundaries() {
    let engine = new_carpentry_craft_engine().expect("應能載入 carpentry.toml");
    let sys = engine.get_system("carpentry").expect("應包含 carpentry 系統");
    let tools_cat = sys
        .categories
        .iter()
        .find(|c| c.key == "tools")
        .expect("應包含 tools 分類");
    let saw_min_skill = tools_cat
        .recipes
        .iter()
        .find(|r| r.id == "saw")
        .expect("應包含 saw 配方")
        .min_skill;
    let oak_min_skill = sys
        .materials
        .iter()
        .find(|m| m.key == "oak")
        .expect("應包含 oak 木材")
        .min_skill;

    let mut world = setup_carpentry_world();
    let (player, _rx) = spawn_carpenter(
        &mut world,
        "BoundaryTester",
        0x0107,
        SessionId(17),
        saw_min_skill - 0.1,
    );
    give_backpack_item(&mut world, player, 0x1034, "Saw", 1, 0, false, Some(50));
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Regular Board",
        4,
        0,
        true,
        None,
    );
    give_backpack_item(&mut world, player, ITEM_ID_INGOT, "Iron Ingot", 4, 0, true, None);

    // 1. 工具配方技能邊界：saw_min_skill - 0.1 -> 拒絕且不扣料；達標 -> 成功
    let below_recipe_err = craft_carpentry_by_recipe(
        &mut world,
        player,
        "saw",
        0,
        CraftRoll::new(0.0, 0.99),
    )
    .expect_err("低於 saw min_skill 應拒絕");
    assert!(matches!(
        below_recipe_err,
        CarpentryError::Craft(CraftError::InsufficientSkill { .. })
    ));
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(0)),
        4
    );
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_INGOT, None),
        4
    );

    if let Some(mut skills) = world.get_mut::<SkillSet>(player) {
        skills.get_skill_mut(SkillId::Carpentry).unwrap().value = saw_min_skill;
    }
    let at_recipe_ok = craft_carpentry_by_recipe(
        &mut world,
        player,
        "saw",
        0,
        CraftRoll::new(0.0, 0.99),
    );
    assert!(at_recipe_ok.is_ok(), "剛好達 saw min_skill 應通過技能門檻檢核");

    // 2. 特殊木種技能邊界：oak_min_skill - 0.1 -> 拒絕且不扣橡木；達標 -> 成功
    give_backpack_item(
        &mut world,
        player,
        ITEM_ID_BOARD,
        "Oak Board",
        4,
        2010,
        true,
        None,
    );
    give_backpack_item(&mut world, player, ITEM_ID_INGOT, "Iron Ingot", 1, 0, true, None);
    if let Some(mut skills) = world.get_mut::<SkillSet>(player) {
        skills.get_skill_mut(SkillId::Carpentry).unwrap().value = oak_min_skill - 0.1;
    }

    let below_oak_err = craft_carpentry_by_recipe(
        &mut world,
        player,
        "jointing_plane",
        1,
        CraftRoll::new(0.0, 0.99),
    )
    .expect_err("低於橡木 min_skill 應拒絕");
    assert!(matches!(
        below_oak_err,
        CarpentryError::Craft(CraftError::InsufficientSkill { .. })
    ));
    assert_eq!(
        count_backpack_items(&mut world, player, ITEM_ID_BOARD, Some(2010)),
        4
    );

    if let Some(mut skills) = world.get_mut::<SkillSet>(player) {
        skills.get_skill_mut(SkillId::Carpentry).unwrap().value = oak_min_skill;
    }
    let at_oak_ok = craft_carpentry_by_recipe(
        &mut world,
        player,
        "jointing_plane",
        1,
        CraftRoll::new(0.0, 0.99),
    )
    .expect("剛好達橡木 min_skill 應可成功製作");
    assert!(matches!(at_oak_ok, CraftOutcome::Success { .. }));
    let crafted_planes = find_backpack_items_by_id(&mut world, player, 0x1030);
    assert_eq!(crafted_planes.len(), 1, "jointing_plane 應以 item_id 0x1030 產出");
    assert_eq!(crafted_planes[0].1.color, 2010);
    assert_eq!(
        world
            .get::<ItemData>(crafted_planes[0].0)
            .expect("jointing_plane 應附加 ItemData")
            .item_type,
        ItemType::Misc
    );
    let remaining_oak_after: u32 = find_backpack_items_by_id(&mut world, player, ITEM_ID_BOARD)
        .into_iter()
        .filter(|(_, item)| item.stackable && item.color == 2010)
        .map(|(_, item)| u32::from(item.amount))
        .sum();
    assert_eq!(remaining_oak_after, 0);
}

#[test]
fn carpentry_toml_recipes_all_resolve_to_explicit_specs_and_tools_ids() {
    let engine = new_carpentry_craft_engine().expect("應能載入 carpentry.toml");
    let sys = engine.get_system("carpentry").expect("應包含 carpentry 系統");

    let expected_tools: &[(&str, u16)] = &[
        ("jointing_plane", 0x1030),
        ("moulding_plane", 0x102C),
        ("smoothing_plane", 0x1032),
        ("saw", 0x1034),
        ("dovetail_saw", 0x1028),
        ("froe", 0x10E5),
        ("draw_knife", 0x10E4),
        ("inshave", 0x10E6),
        ("scorp", 0x10E7),
        ("fishing_pole", 0x0DC0),
    ];

    let tools_cat = sys
        .categories
        .iter()
        .find(|c| c.key == "tools")
        .expect("應包含 tools 分類");
    assert_eq!(
        tools_cat.recipes.len(),
        expected_tools.len(),
        "tools 分類配方數量應與預期對照表一致"
    );

    for cat in &sys.categories {
        for recipe in &cat.recipes {
            let output = CraftedItemOutput {
                recipe_id: recipe.id.clone(),
                item_type: recipe.item_type.clone(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: recipe.base_durability,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_carpentry_item_spec(&output, Some(recipe), DEFAULT_CARPENTRY_ITEM_WEIGHT);
            assert_ne!(
                spec.item_id, ITEM_ID_BOARD,
                "配方 {} ({}) 不應回退為木板 ITEM_ID_BOARD",
                recipe.id, recipe.item_type
            );
            if cat.key == "tools" {
                let (_, expected_id) = expected_tools
                    .iter()
                    .find(|(item_type, _)| *item_type == recipe.item_type)
                    .unwrap_or_else(|| {
                        panic!("未預期之 tools item_type: {}", recipe.item_type)
                    });
                assert_eq!(
                    spec.item_id, *expected_id,
                    "tools 配方 {} item_id 應對齊 ServUO",
                    recipe.item_type
                );
                assert_eq!(spec.item_type, ItemType::Misc);
                assert!(!spec.stackable);
                assert!(spec.weapon_type.is_none());
                assert!(spec.armor_slot.is_none());
                assert!(!spec.is_container);
            }
        }
    }
}
