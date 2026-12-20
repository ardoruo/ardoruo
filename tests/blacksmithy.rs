//! [T-03-30] 打鐵（Blacksmithy）製作配方與鐵砧／熔爐環境檢核整合測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::asset_manager::{
    AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample, TileColumn,
};
use ardor_uo::core::crafting::{
    BUTTON_CATEGORY_BASE, BUTTON_MATERIAL_BASE, BUTTON_RECIPE_BASE, CraftError, CraftOutcome,
    CraftQuality, CraftRoll,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::blacksmithy::{
    BLACKSMITHY_GUMP_ID, BlacksmithyConfig, BlacksmithyError, ITEM_ID_ANVIL_EAST,
    ITEM_ID_SMITH_HAMMER, begin_blacksmithy, craft_blacksmithy_by_recipe,
    handle_blacksmithy_gump_response_with_roll,
};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::item::{
    ArmorSlot, ArmorStats, Durability, ItemData, WeaponStats,
};
use ardor_uo::core::ecs::systems::mining::{ITEM_ID_INGOT, OreType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::smelting::ITEM_ID_FORGE_SMALL;
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment, handle_use_item};
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, create_network_bridge,
};
use ardor_uo::network::codec::UoPacket;

struct TestSmith {
    player: bevy_ecs::prelude::Entity,
    player_serial: u32,
    session_id: SessionId,
    backpack: bevy_ecs::prelude::Entity,
    rx: mpsc::Receiver<EcsToNetEvent>,
}

fn setup_world_with_terrain(terrain: MemoryTerrain) -> World {
    let mut world = World::new();
    let (_net_sender, net_bridge) = create_network_bridge(16, 32);
    world.insert_resource(net_bridge);
    world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
        terrain,
    )));
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<BlacksmithyConfig>();
    world
}

fn static_column(item_id: u16) -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0x0003,
            z: 0,
            flags: 0,
        },
        statics: vec![StaticTileSample {
            item_id,
            z: 0,
            height: 10,
            hue: 0,
            flags: 0,
        }],
    }
}

fn spawn_smith(
    world: &mut World,
    session_id: SessionId,
    blacksmithy_skill: f32,
    x: f32,
    y: f32,
) -> TestSmith {
    let mut skills = SkillSet::new();
    let mut bs = Skill::new(SkillId::Blacksmithy, "Blacksmithy");
    bs.value = blacksmithy_skill;
    skills.add_skill(bs);

    let player_serial = 0x0000_3000 + session_id.0 as u32;
    let mut player_comp = Player::new("acc_smith", "ArdorSmith", player_serial);
    player_comp.player_id = player_serial;

    let player = world
        .spawn((
            player_comp,
            Mobile::default(),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            skills,
            Inventory::new(125, 400),
            SessionLink {
                session_id,
                player_serial,
                persistent_entity_id: u64::from(player_serial),
            },
        ))
        .id();

    let backpack = world
        .spawn((Item::new(0x0E75, "Backpack"), Container::default()))
        .id();
    let bp_serial = 0x4000_2000 + session_id.0 as u32;
    world.entity_mut(player).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        backpack_serial: bp_serial,
        ..Default::default()
    });

    {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        mapping.register_entity_with_serial(player, player_serial);
        mapping.register_entity_with_serial(backpack, bp_serial);
    }

    let (tx, rx) = mpsc::channel(64);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.register_session(session_id, addr, tx);
        bridge.bind_player_entity(
            session_id,
            player,
            format!("acc_{}", session_id.0),
            "ArdorSmith".to_string(),
            player_serial,
            u64::from(player_serial),
        );
    }

    TestSmith {
        player,
        player_serial,
        session_id,
        backpack,
        rx,
    }
}

fn give_hammer(
    world: &mut World,
    smith: &TestSmith,
    serial_offset: u32,
) -> (bevy_ecs::prelude::Entity, u32) {
    let mut hammer = Item::new(ITEM_ID_SMITH_HAMMER, "Smith's Hammer");
    hammer.amount = 1;
    hammer.weight = 4;
    hammer.movable = true;
    let entity = world
        .spawn((
            hammer,
            ItemLocation::Backpack {
                owner: smith.player,
            },
        ))
        .id();
    let serial = 0x4000_6000 + (smith.session_id.0 as u32) * 100 + serial_offset;
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);
    if let Some(mut inv) = world.get_mut::<Inventory>(smith.player) {
        let _ = inv.add_item(entity, 4);
    }
    if let Some(mut container) = world.get_mut::<Container>(smith.backpack) {
        container.items.push(entity);
    }
    (entity, serial)
}

fn give_ingots(
    world: &mut World,
    smith: &TestSmith,
    ore_type: OreType,
    amount: u16,
    serial_offset: u32,
) -> (bevy_ecs::prelude::Entity, u32) {
    let mut ingot = Item::new(ITEM_ID_INGOT, ore_type.ingot_name());
    ingot.amount = amount;
    ingot.color = ore_type.hue();
    ingot.stackable = true;
    ingot.movable = true;
    ingot.weight = amount;
    let entity = world
        .spawn((
            ingot,
            ItemLocation::Backpack {
                owner: smith.player,
            },
        ))
        .id();
    let serial = 0x4000_7000 + (smith.session_id.0 as u32) * 100 + serial_offset;
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);
    if let Some(mut inv) = world.get_mut::<Inventory>(smith.player) {
        let _ = inv.add_item(entity, amount);
    }
    if let Some(mut container) = world.get_mut::<Container>(smith.backpack) {
        container.items.push(entity);
    }
    (entity, serial)
}

fn spawn_world_station(
    world: &mut World,
    item_id: u16,
    name: &str,
    x: f32,
    y: f32,
) -> bevy_ecs::prelude::Entity {
    world
        .spawn((
            Item::new(item_id, name),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
        ))
        .id()
}

fn total_ingot_count(world: &World, player: bevy_ecs::prelude::Entity, ore_type: OreType) -> u32 {
    let Some(inv) = world.get::<Inventory>(player) else {
        return 0;
    };
    inv.items
        .iter()
        .filter_map(|&e| world.get::<Item>(e))
        .filter(|item| item.item_id == ITEM_ID_INGOT && item.color == ore_type.hue())
        .map(|item| u32::from(item.amount))
        .sum()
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
fn rejects_blacksmithy_when_missing_anvil_or_forge_or_out_of_range() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0).with_tile(
        0,
        10,
        10,
        static_column(ITEM_ID_ANVIL_EAST),
    );

    let mut world = setup_world_with_terrain(terrain);
    let mut smith = spawn_smith(&mut world, SessionId(1), 80.0, 10.0, 10.0);
    let (hammer, _) = give_hammer(&mut world, &smith, 1);
    give_ingots(&mut world, &smith, OreType::Iron, 20, 2);

    // 1. 只有靜態鐵砧、沒有熔爐 -> 拒絕開啟與製作，不扣礦錠
    assert_eq!(
        begin_blacksmithy(&mut world, smith.player, hammer),
        Err(BlacksmithyError::MissingForge)
    );
    assert_eq!(
        craft_blacksmithy_by_recipe(
            &mut world,
            smith.player,
            "katana",
            0,
            CraftRoll::new(0.0, 0.5),
        ),
        Err(BlacksmithyError::MissingForge)
    );
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 20);

    // 2. 在距離 3 格處放置熔爐（預設有效半徑為 2 格）-> 仍拒絕
    let far_forge = spawn_world_station(&mut world, ITEM_ID_FORGE_SMALL, "Forge", 13.0, 10.0);
    assert_eq!(
        begin_blacksmithy(&mut world, smith.player, hammer),
        Err(BlacksmithyError::MissingForge)
    );
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 20);
    world.despawn(far_forge);

    // 3. 換到完全沒有鐵砧與熔爐的位置 -> 拒絕（MissingAnvilAndForge）
    if let Some(mut t) = world.get_mut::<Transform>(smith.player) {
        t.position = Vec3::new(50.0, 50.0, 0.0);
    }
    assert_eq!(
        begin_blacksmithy(&mut world, smith.player, hammer),
        Err(BlacksmithyError::MissingAnvilAndForge)
    );
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 20);

    // 4. 在 (51, 50) 放熔爐但無鐵砧 -> 拒絕（MissingAnvil）
    spawn_world_station(&mut world, ITEM_ID_FORGE_SMALL, "Forge", 51.0, 50.0);
    assert_eq!(
        craft_blacksmithy_by_recipe(
            &mut world,
            smith.player,
            "dagger",
            0,
            CraftRoll::new(0.0, 0.5),
        ),
        Err(BlacksmithyError::MissingAnvil)
    );
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 20);

    let packets = collect_packets(&mut smith.rx);
    assert!(
        packets
            .iter()
            .any(|p| matches!(p, UoPacket::MessageUnicode { .. })),
        "缺少鐵砧或熔爐時應下發提示訊息"
    );
}

#[test]
fn crafts_weapon_and_armor_via_double_click_and_gump_when_environment_and_ingots_sufficient() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 21, 20, static_column(ITEM_ID_ANVIL_EAST))
        .with_tile(0, 20, 21, static_column(ITEM_ID_FORGE_SMALL));

    let mut world = setup_world_with_terrain(terrain);
    let mut smith = spawn_smith(&mut world, SessionId(2), 95.0, 20.0, 20.0);
    let (_hammer, hammer_serial) = give_hammer(&mut world, &smith, 1);
    give_ingots(&mut world, &smith, OreType::Iron, 10, 2);
    give_ingots(&mut world, &smith, OreType::DullCopper, 30, 3);

    // 1. 透過 handle_use_item 雙擊鐵鎚，應開啟打鐵 Craft Gump
    handle_use_item(
        &mut world,
        smith.session_id,
        smith.player_serial,
        hammer_serial,
    );
    let packets = collect_packets(&mut smith.rx);
    assert!(
        packets.iter().any(|p| matches!(
            p,
            UoPacket::GenericGump { gump_id, .. } if *gump_id == BLACKSMITHY_GUMP_ID
        )),
        "雙擊打鐵工具應下發 BLACKSMITHY_GUMP_ID 的 GenericGump"
    );

    // 2. 透過 Gump 按鈕製作第 2 個武器配方 (index 1: katana, 需 8 Iron Ingots)，以確定性骰值觸發高品質
    let outcome = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_RECIPE_BASE + 1,
        CraftRoll::new(0.01, 0.01),
    )
    .expect("環境與材料充足時應成功鍛造武士刀")
    .expect("製作應回傳 CraftOutcome");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "katana");
            assert_eq!(item.quality, CraftQuality::Exceptional);
        }
        other => panic!("預期成功產出武士刀，實際: {other:?}"),
    }
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 2);

    // 3. 切換材質為 Dull Copper (index 1) 並切換分類為 Armor (index 2)，製作 plate_chest (index 9, 需 25 Dull Copper Ingots)
    let _ = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_MATERIAL_BASE + 1,
        CraftRoll::new(0.0, 0.5),
    );
    let _ = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_CATEGORY_BASE + 2,
        CraftRoll::new(0.0, 0.5),
    );
    let armor_outcome = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_RECIPE_BASE + 9,
        CraftRoll::new(0.05, 0.99),
    )
    .expect("Dull Copper 材料充足時應成功鍛造板甲胸鎧")
    .expect("應回傳 CraftOutcome");

    match armor_outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "plate_chest");
            assert_eq!(item.quality, CraftQuality::Normal);
            assert_eq!(item.hue, OreType::DullCopper.hue());
        }
        other => panic!("預期成功產出板甲胸鎧，實際: {other:?}"),
    }
    assert_eq!(
        total_ingot_count(&world, smith.player, OreType::DullCopper),
        5
    );

    // 4. 驗證背包中確實新增了武士刀（WeaponStats）與板甲胸鎧（ArmorStats）
    let inv_items = world
        .get::<Inventory>(smith.player)
        .map(|inv| inv.items.clone())
        .unwrap_or_default();

    let has_katana = inv_items.iter().any(|&e| {
        world.get::<Item>(e).is_some_and(|i| i.item_id == 0x13FF)
            && world.get::<WeaponStats>(e).is_some()
            && world.get::<Durability>(e).is_some_and(|d| d.max > 55)
            && world.get::<ItemData>(e).is_some()
    });
    let has_plate = inv_items.iter().any(|&e| {
        world
            .get::<Item>(e)
            .is_some_and(|i| i.item_id == 0x1415 && i.color == OreType::DullCopper.hue())
            && world
                .get::<ArmorStats>(e)
                .is_some_and(|a| a.physical_resistance >= 16)
    });
    assert!(has_katana, "背包應包含附帶高品質加成的武士刀");
    assert!(has_plate, "背包應包含 Dull Copper 色澤的板甲胸鎧");

    // 5. 驗證製作失敗時依 failure_retain_ratio=0.5 損耗一半材料（剩餘 5 顆 Dull Copper 製作失敗應剩 3 顆，消耗 2 顆）
    // 切換回 Weapons (index 0) 製作 dagger (index 0, 需 3 顆)
    let _ = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_CATEGORY_BASE,
        CraftRoll::new(0.0, 0.5),
    );
    let fail_outcome = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_RECIPE_BASE,
        CraftRoll::new(0.99, 0.99),
    )
    .expect("失敗檢定應正常回傳 CraftOutcome::Failed")
    .expect("應有結果");
    assert!(matches!(fail_outcome, CraftOutcome::Failed { .. }));
    // 3 顆 * 0.5 = floor(1.5) = 1 保留，消耗 2 顆 -> 5 - 2 = 3
    assert_eq!(
        total_ingot_count(&world, smith.player, OreType::DullCopper),
        3
    );
}

#[test]
fn rejects_when_skill_or_materials_insufficient_without_consuming_ingots() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 31, 30, static_column(ITEM_ID_ANVIL_EAST))
        .with_tile(0, 30, 31, static_column(ITEM_ID_FORGE_SMALL));

    let mut world = setup_world_with_terrain(terrain);
    let smith = spawn_smith(&mut world, SessionId(3), 20.0, 30.0, 30.0);
    give_ingots(&mut world, &smith, OreType::Iron, 5, 1);

    // 1. 技能不足（20.0 < katana 44.0）-> 安全拒絕且不誤扣鐵錠
    let skill_err = craft_blacksmithy_by_recipe(
        &mut world,
        smith.player,
        "katana",
        0,
        CraftRoll::new(0.0, 0.5),
    );
    assert!(matches!(
        skill_err,
        Err(BlacksmithyError::Craft(
            CraftError::InsufficientSkill { .. }
        ))
    ));
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 5);

    // 2. 提昇技能至 80.0，但鐵錠只有 5 顆（katana 需 8 顆）-> 安全拒絕且不誤扣鐵錠
    if let Some(mut skills) = world.get_mut::<SkillSet>(smith.player)
        && let Some(bs) = skills.get_skill_mut(SkillId::Blacksmithy)
    {
        bs.value = 80.0;
    }
    let mat_err = craft_blacksmithy_by_recipe(
        &mut world,
        smith.player,
        "katana",
        0,
        CraftRoll::new(0.0, 0.5),
    );
    assert!(matches!(
        mat_err,
        Err(BlacksmithyError::Craft(
            CraftError::InsufficientMaterials { .. }
        ))
    ));
    assert_eq!(total_ingot_count(&world, smith.player, OreType::Iron), 5);

    // 3. 驗證背包內沒有多出任何成品武器
    let inv_len = world
        .get::<Inventory>(smith.player)
        .map(|inv| inv.items.len())
        .unwrap_or(0);
    assert_eq!(inv_len, 1, "拒絕製作時背包應只保留原本那疊鐵錠");
}

#[test]
fn crafts_new_recipes_with_expected_graphic_id_and_weight_via_public_api() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 21, 20, static_column(ITEM_ID_ANVIL_EAST))
        .with_tile(0, 20, 21, static_column(ITEM_ID_FORGE_SMALL));

    let mut world = setup_world_with_terrain(terrain);
    let smith = spawn_smith(&mut world, SessionId(10), 100.0, 20.0, 20.0);
    let (_hammer, _hammer_serial) = give_hammer(&mut world, &smith, 1);
    give_ingots(&mut world, &smith, OreType::Iron, 100, 2);

    let cases = [
        ("cutlass", 0x1441_u16, 8_u16),
        ("scimitar", 0x13B6_u16, 5_u16),
        ("bronze_shield", 0x1B72_u16, 6_u16),
        ("ringmail_sleeves", 0x13EE_u16, 14_u16),
        ("bascinet", 0x140C_u16, 5_u16),
        ("female_plate_chest", 0x1C04_u16, 4_u16),
    ];

    for (recipe_id, expected_item_id, expected_weight) in cases {
        let outcome = craft_blacksmithy_by_recipe(
            &mut world,
            smith.player,
            recipe_id,
            0,
            CraftRoll::new(0.01, 0.50),
        )
        .unwrap_or_else(|err| panic!("配方 {recipe_id} 應可成功鍛造，實際錯誤: {err:?}"));

        match outcome {
            CraftOutcome::Success { item, .. } => {
                assert_eq!(item.recipe_id, recipe_id);
            }
            other => panic!("配方 {recipe_id} 預期成功，實際: {other:?}"),
        }

        let inv_items = world
            .get::<Inventory>(smith.player)
            .map(|inv| inv.items.clone())
            .unwrap_or_default();

        let found = inv_items.iter().any(|&e| {
            world.get::<Item>(e).is_some_and(|i| {
                i.item_id == expected_item_id && i.weight == expected_weight
            })
        });
        assert!(
            found,
            "配方 {recipe_id} 產出應具 graphic id 0x{expected_item_id:04X} 與重量 {expected_weight}"
        );
    }
}

fn assert_six_recipes_weight_bounds_for_smith(
    world: &mut World,
    smith: &TestSmith,
    target_skill: f32,
) {
    let cases = [
        ("cutlass", 0x1441_u16, 8_u16),
        ("scimitar", 0x13B6_u16, 5_u16),
        ("bronze_shield", 0x1B72_u16, 6_u16),
        ("ringmail_sleeves", 0x13EE_u16, 14_u16),
        ("bascinet", 0x140C_u16, 5_u16),
        ("female_plate_chest", 0x1C04_u16, 4_u16),
    ];

    for (recipe_id, expected_item_id, expected_weight) in cases {
        if let Some(mut skills) = world.get_mut::<SkillSet>(smith.player)
            && let Some(bs) = skills.get_skill_mut(SkillId::Blacksmithy)
        {
            bs.value = target_skill;
        }

        let before_items = world
            .get::<Inventory>(smith.player)
            .map(|inv| inv.items.clone())
            .unwrap_or_default();

        let outcome = craft_blacksmithy_by_recipe(
            world,
            smith.player,
            recipe_id,
            0,
            CraftRoll::new(0.01, 0.50),
        )
        .unwrap_or_else(|err| {
            panic!("技能 {target_skill:.1} 鍛造配方 {recipe_id} 應成功，實際錯誤: {err:?}")
        });

        match outcome {
            CraftOutcome::Success { item, .. } => {
                assert_eq!(item.recipe_id, recipe_id);
            }
            other => panic!("技能 {target_skill:.1} 配方 {recipe_id} 預期成功，實際: {other:?}"),
        }

        let after_items = world
            .get::<Inventory>(smith.player)
            .map(|inv| inv.items.clone())
            .unwrap_or_default();
        let new_entities: Vec<_> = after_items
            .into_iter()
            .filter(|e| !before_items.contains(e))
            .collect();
        assert_eq!(
            new_entities.len(),
            1,
            "技能 {target_skill:.1} 配方 {recipe_id} 應於背包新增 1 件成品"
        );

        let crafted = world
            .get::<Item>(new_entities[0])
            .expect("新增成品實體必須具備 Item 元件");
        assert_eq!(
            crafted.item_id, expected_item_id,
            "技能 {target_skill:.1} 配方 {recipe_id} 產出 graphic id 應為 0x{expected_item_id:04X}"
        );
        assert!(
            crafted.weight > 0,
            "技能 {target_skill:.1} 配方 {recipe_id} 產出權重不可坍縮為 0"
        );
        assert_eq!(
            crafted.weight, expected_weight,
            "技能 {target_skill:.1} 配方 {recipe_id} 產出權重應等於上界 {expected_weight}，實際 {}",
            crafted.weight
        );
    }
}

#[test]
fn crafts_six_recipes_at_skill_70_and_71_within_expected_weight_bounds() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 21, 20, static_column(ITEM_ID_ANVIL_EAST))
        .with_tile(0, 20, 21, static_column(ITEM_ID_FORGE_SMALL));

    let mut world = setup_world_with_terrain(terrain);
    let smith_70 = spawn_smith(&mut world, SessionId(11), 70.0, 20.0, 20.0);
    let (_hammer_70, _) = give_hammer(&mut world, &smith_70, 1);
    give_ingots(&mut world, &smith_70, OreType::Iron, 100, 2);

    let smith_71 = spawn_smith(&mut world, SessionId(12), 71.0, 20.0, 20.0);
    let (_hammer_71, _) = give_hammer(&mut world, &smith_71, 1);
    give_ingots(&mut world, &smith_71, OreType::Iron, 100, 2);

    assert_six_recipes_weight_bounds_for_smith(&mut world, &smith_70, 70.0);
    assert_six_recipes_weight_bounds_for_smith(&mut world, &smith_71, 71.0);
}

#[test]
fn crafts_dragon_scale_four_pieces_with_expected_item_id_and_armor_slot_via_gump() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 21, 20, static_column(ITEM_ID_ANVIL_EAST))
        .with_tile(0, 20, 21, static_column(ITEM_ID_FORGE_SMALL));

    let mut world = setup_world_with_terrain(terrain);
    let smith = spawn_smith(&mut world, SessionId(13), 100.0, 20.0, 20.0);
    let (hammer, _hammer_serial) = give_hammer(&mut world, &smith, 1);
    give_ingots(&mut world, &smith, OreType::Iron, 100, 2);

    // 1. 驗證整合層配方載入：dragon_scale 材料與 armor 分類均已自 blacksmithy.toml 載入
    let (armor_cat_idx, recipe_indices) = {
        let config = world.resource::<BlacksmithyConfig>();
        assert!(
            config
                .system_def
                .materials
                .iter()
                .any(|m| m.key == "dragon_scale" && m.resource_item == "dragon_scale"),
            "blacksmithy.toml 應載入 dragon_scale 材質定義"
        );
        let armor_cat_idx = config
            .system_def
            .categories
            .iter()
            .position(|c| c.key == "armor")
            .expect("blacksmithy.toml 應包含 armor 分類");
        let recipes = &config.system_def.categories[armor_cat_idx].recipes;
        let targets = [
            ("dragon_scale_gloves", 0x2643_u16, ArmorSlot::Hands),
            ("dragon_scale_arms", 0x2657_u16, ArmorSlot::Arms),
            ("dragon_scale_legs", 0x2647_u16, ArmorSlot::Legs),
            ("dragon_scale_helm", 0x2645_u16, ArmorSlot::Head),
        ];
        let mut resolved = Vec::with_capacity(targets.len());
        for (recipe_id, expected_item_id, expected_slot) in targets {
            let rec_idx = recipes
                .iter()
                .position(|r| r.id == recipe_id)
                .unwrap_or_else(|| panic!("armor 分類應載入配方 {recipe_id}"));
            resolved.push((recipe_id, rec_idx, expected_item_id, expected_slot));
        }
        (armor_cat_idx, resolved)
    };

    // 2. 開啟打鐵 Gump 並切換至 armor 分類
    begin_blacksmithy(&mut world, smith.player, hammer).expect("應可開啟打鐵製作選單");
    let _ = handle_blacksmithy_gump_response_with_roll(
        &mut world,
        smith.player,
        BUTTON_CATEGORY_BASE + armor_cat_idx as u32,
        CraftRoll::new(0.0, 0.5),
    )
    .expect("切換至 armor 分類不應失敗");

    // 3. 以決定性 roll 逐件實鍛造 4 件龍鱗甲，斷言產出 Item 的 item_id 與 ArmorStats.slot
    for (recipe_id, rec_idx, expected_item_id, expected_slot) in recipe_indices {
        let before_items = world
            .get::<Inventory>(smith.player)
            .map(|inv| inv.items.clone())
            .unwrap_or_default();

        let outcome = handle_blacksmithy_gump_response_with_roll(
            &mut world,
            smith.player,
            BUTTON_RECIPE_BASE + rec_idx as u32,
            CraftRoll::new(0.01, 0.50),
        )
        .unwrap_or_else(|err| panic!("配方 {recipe_id} 應可成功鍛造，實際錯誤: {err:?}"))
        .expect("鍛造應回傳 CraftOutcome");

        match outcome {
            CraftOutcome::Success { item, .. } => {
                assert_eq!(item.recipe_id, recipe_id);
            }
            other => panic!("配方 {recipe_id} 預期成功，實際: {other:?}"),
        }

        let after_items = world
            .get::<Inventory>(smith.player)
            .map(|inv| inv.items.clone())
            .unwrap_or_default();
        let new_entities: Vec<_> = after_items
            .into_iter()
            .filter(|e| !before_items.contains(e))
            .collect();
        assert_eq!(
            new_entities.len(),
            1,
            "配方 {recipe_id} 應於背包新增 1 件成品"
        );

        let crafted_item = world
            .get::<Item>(new_entities[0])
            .expect("新增成品實體必須具備 Item 元件");
        assert_eq!(
            crafted_item.item_id, expected_item_id,
            "配方 {recipe_id} 產出 item_id 應為 0x{expected_item_id:04X}"
        );

        let armor_stats = world
            .get::<ArmorStats>(new_entities[0])
            .expect("龍鱗甲成品實體必須具備 ArmorStats 元件");
        assert_eq!(
            armor_stats.slot, expected_slot,
            "配方 {recipe_id} 產出 armor_slot 應為 {expected_slot:?}"
        );
    }
}
