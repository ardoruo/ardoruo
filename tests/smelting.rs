//! [T-03-27] 礦石熔煉（Smelting）整合測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::asset_manager::{
    AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample, TileColumn,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::mining::{
    ITEM_ID_INGOT, ITEM_ID_ORE_LARGE, ITEM_ID_ORE_MEDIUM, ITEM_ID_ORE_SMALL, OreType,
};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::smelting::{
    ITEM_ID_FORGE_SMALL, SmeltingConfig, SmeltingError, attempt_smelt_selection_with_roll,
    begin_smelting,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment, handle_use_item};
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, create_network_bridge,
};
use ardor_uo::core::target_cursor::{
    RawTargetResponse, TargetCursorRegistry, TargetSelection, dispatch_target_response_in_world,
};
use ardor_uo::network::codec::UoPacket;

struct TestSmelter {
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
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SmeltingConfig>();
    world
}

fn forge_static_column() -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0x0003,
            z: 0,
            flags: 0,
        },
        statics: vec![StaticTileSample {
            item_id: ITEM_ID_FORGE_SMALL,
            z: 0,
            height: 10,
            hue: 0,
            flags: 0,
        }],
    }
}

fn grass_column() -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0x0003,
            z: 0,
            flags: 0,
        },
        statics: Vec::new(),
    }
}

fn spawn_smelter(
    world: &mut World,
    session_id: SessionId,
    mining_skill: f32,
    x: f32,
    y: f32,
) -> TestSmelter {
    let mut skills = SkillSet::new();
    let mut mining = Skill::new(SkillId::Mining, "Mining");
    mining.value = mining_skill;
    skills.add_skill(mining);

    let player_serial = 0x0000_2000 + session_id.0 as u32;
    let mut player_comp = Player::new("acc_smelter", "Smelter", player_serial);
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
    let bp_serial = 0x4000_1000 + session_id.0 as u32;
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
            "Smelter".to_string(),
            player_serial,
            u64::from(player_serial),
        );
    }

    TestSmelter {
        player,
        player_serial,
        session_id,
        backpack,
        rx,
    }
}

fn give_ore(
    world: &mut World,
    smelter: &TestSmelter,
    ore_type: OreType,
    item_id: u16,
    amount: u16,
    serial_offset: u32,
) -> (bevy_ecs::prelude::Entity, u32) {
    let mut ore = Item::new(item_id, ore_type.ore_name());
    ore.amount = amount;
    ore.color = ore_type.hue();
    ore.stackable = true;
    ore.movable = true;
    ore.weight = 12 * amount;
    let entity = world
        .spawn((
            ore,
            ItemLocation::Backpack {
                owner: smelter.player,
            },
        ))
        .id();
    let serial = 0x4000_5000 + (smelter.session_id.0 as u32) * 100 + serial_offset;
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);
    if let Some(mut inv) = world.get_mut::<Inventory>(smelter.player) {
        let _ = inv.add_item(entity, 12 * amount);
    }
    if let Some(mut container) = world.get_mut::<Container>(smelter.backpack) {
        container.items.push(entity);
    }
    (entity, serial)
}

fn count_ingots_in_backpack(
    world: &mut World,
    player: bevy_ecs::prelude::Entity,
    ore_type: OreType,
) -> u32 {
    let mut total = 0u32;
    let mut q = world.query::<(&Item, &ItemLocation)>();
    for (item, loc) in q.iter(world) {
        if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
            && item.item_id == ITEM_ID_INGOT
            && item.color == ore_type.hue()
        {
            total += u32::from(item.amount);
        }
    }
    total
}

#[test]
fn test_double_click_ore_and_smelt_at_static_forge_succeeds() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0).with_tile(
        0,
        12,
        10,
        forge_static_column(),
    );
    let mut world = setup_world_with_terrain(terrain);
    let mut smelter = spawn_smelter(&mut world, SessionId(1), 50.0, 10.0, 10.0);
    let (ore_entity, ore_serial) =
        give_ore(&mut world, &smelter, OreType::Iron, ITEM_ID_ORE_LARGE, 3, 1);

    // 雙擊礦石應下發 0x6C 目標游標
    handle_use_item(
        &mut world,
        smelter.session_id,
        smelter.player_serial,
        ore_serial,
    );

    let mut received_cursor_id = None;
    while let Ok(ev) = smelter.rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest { cursor_id, .. }) = ev {
            received_cursor_id = Some(cursor_id);
        }
    }
    let cursor_id = received_cursor_id.expect("雙擊礦石應發送 0x6C TargetRequest");

    // 選取距離 2 格內的靜態熔爐 (12, 10)
    let raw = RawTargetResponse {
        cursor_target: 1,
        cursor_id,
        cursor_flags: 0,
        target_serial: 0,
        x: 12,
        y: 10,
        z: 0,
        graphic: ITEM_ID_FORGE_SMALL,
    };
    let handled = dispatch_target_response_in_world(
        &mut world,
        smelter.session_id,
        smelter.player_serial,
        raw,
    );
    assert!(handled, "0x6C 回呼應成功派送並執行熔煉");

    // 50.0 Mining 對 Iron (0.0 + 25.0) 必成；Large Ore (0x19B9) 1:2 產出 2 顆 Iron Ingot
    assert_eq!(
        world.get::<Item>(ore_entity).map(|i| i.amount).unwrap_or(0),
        2
    );
    assert_eq!(
        count_ingots_in_backpack(&mut world, smelter.player, OreType::Iron),
        2
    );
}

#[test]
fn test_smelt_at_world_forge_entity_and_stack_ingots() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
    let mut world = setup_world_with_terrain(terrain);
    let smelter = spawn_smelter(&mut world, SessionId(2), 100.0, 20.0, 20.0);

    // 在世界生成動態熔爐實體（距離 1 格）
    let mut forge_item = Item::new(ITEM_ID_FORGE_SMALL, "Forge");
    forge_item.movable = false;
    let forge_entity = world
        .spawn((forge_item, Transform::new(Vec3::new(21.0, 20.0, 0.0), 0, 0)))
        .id();
    let forge_serial = 0x4000_9999;
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(forge_entity, forge_serial);

    let (ore_entity, _) = give_ore(
        &mut world,
        &smelter,
        OreType::Valorite,
        ITEM_ID_ORE_LARGE,
        2,
        1,
    );

    let selection = TargetSelection::Entity {
        serial: forge_serial,
        x: 21,
        y: 20,
        z: 0,
        graphic: ITEM_ID_FORGE_SMALL,
    };

    // 第一次熔煉：消耗 1 顆，產出 2 個 Valorite Ingot
    let out1 =
        attempt_smelt_selection_with_roll(&mut world, smelter.player, ore_entity, selection, 0.0)
            .expect("熔煉不應回傳錯誤")
            .expect("應產生結果");
    assert!(out1.succeeded);
    assert_eq!(out1.ore_consumed, 1);
    assert_eq!(out1.ore_remaining, 1);
    assert_eq!(out1.ingots_produced, 2);

    // 第二次熔煉：消耗最後 1 顆，應移除礦石實體並疊加至現有 Valorite Ingot
    let out2 =
        attempt_smelt_selection_with_roll(&mut world, smelter.player, ore_entity, selection, 0.0)
            .expect("熔煉不應回傳錯誤")
            .expect("應產生結果");
    assert!(out2.succeeded);
    assert_eq!(out2.ore_remaining, 0);
    assert!(world.get_entity(ore_entity).is_err());
    assert_eq!(
        count_ingots_in_backpack(&mut world, smelter.player, OreType::Valorite),
        4
    );
}

#[test]
fn test_smelt_failure_deducts_partial_ore_without_producing_ingots() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0).with_tile(
        0,
        10,
        11,
        forge_static_column(),
    );
    let mut world = setup_world_with_terrain(terrain);
    let smelter = spawn_smelter(&mut world, SessionId(3), 0.0, 10.0, 10.0);
    let (ore_entity, _) = give_ore(&mut world, &smelter, OreType::Iron, ITEM_ID_ORE_LARGE, 5, 1);

    let selection = TargetSelection::Location {
        x: 10,
        y: 11,
        z: 0,
        graphic: ITEM_ID_FORGE_SMALL,
    };

    // Mining 0.0 對 Iron 基礎成功率為 0.50，roll = 0.90 必敗
    let outcome =
        attempt_smelt_selection_with_roll(&mut world, smelter.player, ore_entity, selection, 0.90)
            .expect("失敗檢定仍應回傳 Ok(Some(outcome))")
            .expect("應有結果");

    assert!(!outcome.succeeded);
    assert_eq!(outcome.ore_consumed, 2); // 5 / 2 = 2
    assert_eq!(outcome.ore_remaining, 3);
    assert_eq!(outcome.ingots_produced, 0);
    assert_eq!(
        world.get::<Item>(ore_entity).map(|i| i.amount).unwrap_or(0),
        3
    );
    assert_eq!(
        count_ingots_in_backpack(&mut world, smelter.player, OreType::Iron),
        0
    );
}

#[test]
fn test_smelt_rejects_non_forge_and_out_of_range_and_insufficient_skill() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 11, 10, grass_column())
        .with_tile(0, 15, 10, forge_static_column()) // 距離 5 格，超過預設 2 格
        .with_tile(0, 10, 11, forge_static_column()); // 距離 1 格
    let mut world = setup_world_with_terrain(terrain);
    let smelter = spawn_smelter(&mut world, SessionId(4), 30.0, 10.0, 10.0);
    let (valorite_ore, _) = give_ore(
        &mut world,
        &smelter,
        OreType::Valorite,
        ITEM_ID_ORE_LARGE,
        4,
        1,
    );

    // 1. 非熔爐地形應回傳 NotAForge 且不扣礦石
    let err_non_forge = attempt_smelt_selection_with_roll(
        &mut world,
        smelter.player,
        valorite_ore,
        TargetSelection::Location {
            x: 11,
            y: 10,
            z: 0,
            graphic: 0,
        },
        0.0,
    )
    .expect_err("非熔爐應被拒絕");
    assert_eq!(err_non_forge, SmeltingError::NotAForge);

    // 2. 距離過遠應回傳 OutOfRange 且不扣礦石
    let err_far = attempt_smelt_selection_with_roll(
        &mut world,
        smelter.player,
        valorite_ore,
        TargetSelection::Location {
            x: 15,
            y: 10,
            z: 0,
            graphic: ITEM_ID_FORGE_SMALL,
        },
        0.0,
    )
    .expect_err("超距熔爐應被拒絕");
    assert_eq!(
        err_far,
        SmeltingError::OutOfRange {
            distance: 5,
            max_range: 2
        }
    );

    // 3. 技能不足 Valorite (需要 99，目前 30) 應回傳 InsufficientSkill 且不扣礦石
    let err_skill = attempt_smelt_selection_with_roll(
        &mut world,
        smelter.player,
        valorite_ore,
        TargetSelection::Location {
            x: 10,
            y: 11,
            z: 0,
            graphic: ITEM_ID_FORGE_SMALL,
        },
        0.0,
    )
    .expect_err("技能不足應被拒絕");
    assert_eq!(
        err_skill,
        SmeltingError::InsufficientSkill {
            required: 99,
            current: 30,
            ore: OreType::Valorite
        }
    );

    // 確認上述所有拒絕情境皆未扣減礦石
    assert_eq!(
        world
            .get::<Item>(valorite_ore)
            .map(|i| i.amount)
            .unwrap_or(0),
        4
    );
}

#[test]
fn test_small_ore_requires_two_units_and_medium_ore_is_one_to_one() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0).with_tile(
        0,
        10,
        11,
        forge_static_column(),
    );
    let mut world = setup_world_with_terrain(terrain);
    let smelter = spawn_smelter(&mut world, SessionId(5), 50.0, 10.0, 10.0);

    // 僅有 1 顆 Small Ore (0x19B7) 應直接拒絕
    let (single_small, _) = give_ore(&mut world, &smelter, OreType::Iron, ITEM_ID_ORE_SMALL, 1, 1);
    let err_begin = begin_smelting(&mut world, smelter.player, single_small)
        .expect_err("1 顆小堆礦石應無法啟動熔煉");
    assert_eq!(
        err_begin,
        SmeltingError::InsufficientOreAmount {
            required: 2,
            available: 1
        }
    );

    // 2 顆 Small Ore 可熔煉成 1 個礦錠
    let (two_small, _) = give_ore(&mut world, &smelter, OreType::Iron, ITEM_ID_ORE_SMALL, 2, 2);
    let out_small = attempt_smelt_selection_with_roll(
        &mut world,
        smelter.player,
        two_small,
        TargetSelection::Location {
            x: 10,
            y: 11,
            z: 0,
            graphic: ITEM_ID_FORGE_SMALL,
        },
        0.0,
    )
    .expect("2 顆小堆礦石應可熔煉")
    .expect("應有結果");
    assert_eq!(out_small.ore_consumed, 2);
    assert_eq!(out_small.ingots_produced, 1);

    // Medium Ore (0x19B8) 為 1:1
    let (med_ore, _) = give_ore(
        &mut world,
        &smelter,
        OreType::Copper,
        ITEM_ID_ORE_MEDIUM,
        1,
        3,
    );
    // 技能 50.0 不足 Copper (75.0)，調整技能為 100.0 後測試
    if let Some(mut skills) = world.get_mut::<SkillSet>(smelter.player)
        && let Some(mining) = skills.get_skill_mut(SkillId::Mining)
    {
        mining.value = 100.0;
    }
    let out_med = attempt_smelt_selection_with_roll(
        &mut world,
        smelter.player,
        med_ore,
        TargetSelection::Location {
            x: 10,
            y: 11,
            z: 0,
            graphic: ITEM_ID_FORGE_SMALL,
        },
        0.0,
    )
    .expect("中堆礦石應可熔煉")
    .expect("應有結果");
    assert_eq!(out_med.ore_consumed, 1);
    assert_eq!(out_med.ingots_produced, 1);
}
