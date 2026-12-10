//! [T-03-26] 採礦（Mining）礦脈採集與資源點再生整合測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::World;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::asset_manager::{
    AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, TileColumn,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::harvest::{HarvestBank, HarvestKind, MIN_RESPAWN_SECS};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::mining::{
    ITEM_ID_ORE_LARGE, ITEM_ID_PICKAXE, ITEM_ID_SHOVEL, InsufficientSkillBehavior, MiningConfig,
    MiningError, MiningVein, OreType, attempt_mine_selection, begin_mining, mine_terrain_location,
    mine_vein_entity,
};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, spawner_tick_at};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment, handle_use_item};
use ardor_uo::core::network_bridge::{
    ActionLock, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, create_network_bridge,
};
use ardor_uo::core::target_cursor::{
    RawTargetResponse, TargetCursorRegistry, TargetSelection, dispatch_target_response_in_world,
};
use ardor_uo::network::codec::UoPacket;

struct TestMiner {
    player: bevy_ecs::prelude::Entity,
    player_serial: u32,
    session_id: SessionId,
    backpack: bevy_ecs::prelude::Entity,
    tool: bevy_ecs::prelude::Entity,
    tool_serial: u32,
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
    world.init_resource::<HarvestBank>();
    world.init_resource::<MiningConfig>();
    world
}

fn mountain_column() -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0x00DC, // 山壁地形 ID
            z: 0,
            flags: 0,
        },
        statics: Vec::new(),
    }
}

fn grass_column() -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0x0003, // 一般草地地形 ID
            z: 0,
            flags: 0,
        },
        statics: Vec::new(),
    }
}

fn spawn_miner_with_backpack(
    world: &mut World,
    session_id: SessionId,
    mining_skill: f32,
    x: f32,
    y: f32,
    tool_item_id: u16,
) -> TestMiner {
    let mut skills = SkillSet::new();
    let mut mining = Skill::new(SkillId::Mining, "Mining");
    mining.value = mining_skill;
    skills.add_skill(mining);

    let player_serial = 0x0000_1000 + session_id.0 as u32;
    let mut player_comp = Player::new("acc_miner", "Miner", player_serial);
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

    let mut tool_item = Item::new(tool_item_id, "Mining Tool");
    tool_item.durability = 50;
    tool_item.max_durability = 50;
    let tool = world
        .spawn((tool_item, ItemLocation::Backpack { owner: player }))
        .id();

    let tool_serial = 0x4000_2000 + session_id.0 as u32;
    {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        mapping.register_entity_with_serial(player, player_serial);
        mapping.register_entity_with_serial(backpack, bp_serial);
        mapping.register_entity_with_serial(tool, tool_serial);
    }
    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        let _ = inv.add_item(tool, 10);
    }
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(tool);
    }

    let (tx, rx) = mpsc::channel(64);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.register_session(session_id, addr, tx);
        bridge.bind_player_entity(
            session_id,
            player,
            format!("acc_{}", session_id.0),
            "Miner".to_string(),
            player_serial,
            u64::from(player_serial),
        );
    }

    TestMiner {
        player,
        player_serial,
        session_id,
        backpack,
        tool,
        tool_serial,
        rx,
    }
}

fn drain_sent_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            out.push(pkt);
        }
    }
    out
}

#[test]
fn double_click_mining_tool_sends_0x6c_cursor_and_yields_ore_to_backpack() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 600, 600, 0)
        .with_tile(0, 101, 100, mountain_column());

    let mut world = setup_world_with_terrain(terrain);
    let mut miner = spawn_miner_with_backpack(
        &mut world,
        SessionId(1),
        100.0,
        100.0,
        100.0,
        ITEM_ID_PICKAXE,
    );

    // 1. 透過 0x06 雙擊十字鎬觸發 0x6C 目標游標
    handle_use_item(
        &mut world,
        miner.session_id,
        miner.player_serial,
        miner.tool_serial,
    );

    let packets = drain_sent_packets(&mut miner.rx);
    let cursor_id = packets
        .iter()
        .find_map(|pkt| match pkt {
            UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
            _ => None,
        })
        .expect("雙擊採礦工具應下發 0x6C TargetRequest 封包");

    // 2. 模擬客戶端回傳 0x6C 選取合法山壁座標 (101, 100)
    let handled = dispatch_target_response_in_world(
        &mut world,
        miner.session_id,
        miner.player_serial,
        RawTargetResponse {
            cursor_target: 1,
            cursor_id,
            cursor_flags: 0,
            target_serial: 0,
            x: 101,
            y: 100,
            z: 0,
            graphic: 0,
        },
    );
    assert!(handled, "0x6C 回呼應成功派送並執行採礦");

    // 3. 驗證背包內新增礦石且工具耐久消耗 1
    let bp_items = world
        .get::<Container>(miner.backpack)
        .expect("應有背包容器")
        .items
        .clone();
    assert_eq!(bp_items.len(), 2, "背包應包含工具與 1 份新採得礦石");
    let ore_entity = bp_items[1];
    let ore_item = world.get::<Item>(ore_entity).expect("礦石應有 Item 組件");
    assert_eq!(ore_item.item_id, ITEM_ID_ORE_LARGE);
    assert_eq!(ore_item.amount, 1);
    assert_eq!(
        world.get::<ItemLocation>(ore_entity).copied(),
        Some(ItemLocation::Backpack {
            owner: miner.player
        })
    );
    assert_eq!(
        world.get::<Item>(miner.tool).expect("工具存在").durability,
        49
    );

    // 4. 驗證有發送 AddToContainer 封包至客戶端
    let post_packets = drain_sent_packets(&mut miner.rx);
    assert!(
        post_packets
            .iter()
            .any(|p| matches!(p, UoPacket::AddToContainer(_))),
        "產出礦石放入背包時應發送 AddToContainer 封包"
    );
}

#[test]
fn mining_high_tier_vein_handles_insufficient_skill_fallback_and_fail_modes() {
    let mut world = setup_world_with_terrain(MemoryTerrain::new());
    let novice =
        spawn_miner_with_backpack(&mut world, SessionId(2), 10.0, 200.0, 200.0, ITEM_ID_SHOVEL);
    let master = spawn_miner_with_backpack(
        &mut world,
        SessionId(3),
        100.0,
        200.0,
        200.0,
        ITEM_ID_SHOVEL,
    );

    let mut vein_item = Item::new(ITEM_ID_ORE_LARGE, "Valorite Vein");
    vein_item.amount = 5;
    vein_item.color = OreType::Valorite.hue();
    let vein = world
        .spawn((
            Transform::new(Vec3::new(201.0, 200.0, 0.0), 0, 0),
            vein_item,
            MiningVein::new(OreType::Valorite),
        ))
        .id();

    let now = Instant::now();

    // 1. 預設模式 FallbackToIron：技能不足 Valorite (99) 退回產出 Iron Ore
    let fallback_out = mine_vein_entity(&mut world, novice.player, novice.tool, vein, now)
        .expect("預設退回模式應產出基礎鐵礦");
    assert_eq!(fallback_out.target_ore, OreType::Valorite);
    assert_eq!(fallback_out.yielded_ore, OreType::Iron);
    assert!(fallback_out.fallback_to_iron);
    assert_eq!(
        world.get::<Item>(fallback_out.ore_entity).unwrap().color,
        OreType::Iron.hue()
    );

    // 2. 切換為 Fail 模式：技能不足應安全拒絕且不消耗礦脈庫存
    world
        .resource_mut::<MiningConfig>()
        .insufficient_skill_behavior = InsufficientSkillBehavior::Fail;
    let remaining_before = world.get::<Item>(vein).unwrap().amount;
    let fail_err = mine_vein_entity(&mut world, novice.player, novice.tool, vein, now)
        .expect_err("Fail 模式下技能不足應拒絕採集");
    assert!(matches!(
        fail_err,
        MiningError::InsufficientSkill {
            ore: OreType::Valorite,
            ..
        }
    ));
    assert_eq!(
        world.get::<Item>(vein).unwrap().amount,
        remaining_before,
        "技能不足拒絕時不得扣除礦脈庫存"
    );

    // 3. 宗師礦工 (Mining = 100) 成功產出 Valorite Ore
    let gm_out = mine_vein_entity(&mut world, master.player, master.tool, vein, now)
        .expect("宗師礦工應成功採得 Valorite 礦石");
    assert_eq!(gm_out.yielded_ore, OreType::Valorite);
    assert!(!gm_out.fallback_to_iron);
    assert_eq!(
        world.get::<Item>(gm_out.ore_entity).unwrap().color,
        OreType::Valorite.hue()
    );
}

#[test]
fn mining_terrain_vein_depletes_and_regenerates_after_cooldown() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 600, 600, 0)
        .with_tile(0, 300, 300, mountain_column());

    let mut world = setup_world_with_terrain(terrain);
    let miner = spawn_miner_with_backpack(
        &mut world,
        SessionId(4),
        100.0,
        299.0,
        300.0,
        ITEM_ID_PICKAXE,
    );

    let cooldown = Duration::from_secs(MIN_RESPAWN_SECS);
    world
        .resource_mut::<HarvestBank>()
        .configure_chunk(0, 300, 300, HarvestKind::Ore, 2, cooldown);

    let t0 = Instant::now();
    let r1 = mine_terrain_location(&mut world, miner.player, miner.tool, 300, 300, 0, t0)
        .expect("第 1 次採礦應成功");
    assert_eq!(r1.remaining_in_vein, 1);
    assert!(!r1.depleted);

    let r2 = mine_terrain_location(&mut world, miner.player, miner.tool, 300, 300, 0, t0)
        .expect("第 2 次採礦應成功並耗盡礦脈");
    assert_eq!(r2.remaining_in_vein, 0);
    assert!(r2.depleted);
    assert_eq!(r2.cooldown_secs, MIN_RESPAWN_SECS);

    // 耗盡期間無法再採
    let err = mine_terrain_location(
        &mut world,
        miner.player,
        miner.tool,
        300,
        300,
        0,
        t0 + Duration::from_secs(30),
    )
    .expect_err("礦脈耗盡期間應安全拒絕");
    assert!(matches!(err, MiningError::VeinDepleted { .. }));

    // 冷卻到期後再生恢復至滿額
    let regenerated = world
        .resource_mut::<HarvestBank>()
        .respawn_expired_with_now(t0 + cooldown);
    assert_eq!(regenerated, 1);

    let r3 = mine_terrain_location(
        &mut world,
        miner.player,
        miner.tool,
        300,
        300,
        0,
        t0 + cooldown,
    )
    .expect("再生後應可再次採礦");
    assert_eq!(r3.remaining_in_vein, 1);
}

#[test]
fn mining_spawner_resource_node_depletion_triggers_spawner_respawn() {
    let mut world = setup_world_with_terrain(MemoryTerrain::new());
    let miner = spawn_miner_with_backpack(
        &mut world,
        SessionId(5),
        100.0,
        400.0,
        400.0,
        ITEM_ID_PICKAXE,
    );

    let spawner_comp = SpawnerComponent::new(
        "ore_vein_spawner",
        vec![SpawnEntry::resource_node(
            ITEM_ID_ORE_LARGE,
            "iron_vein",
            1,
            Some("ore".to_string()),
        )],
        1,
        0,
        5,
        5,
    );
    let spawner_entity = world
        .spawn((
            Transform::new(Vec3::new(401.0, 400.0, 0.0), 0, 0),
            spawner_comp,
        ))
        .id();

    let t0 = Instant::now();
    spawner_tick_at(&mut world, t0);

    let vein_entity = world
        .get::<SpawnerComponent>(spawner_entity)
        .unwrap()
        .active_entities
        .iter()
        .find_map(|s| s.entity)
        .expect("Spawner 應生成 1 個礦脈資源節點");

    // 採盡該礦脈節點（amount: 1 -> 0）
    let out = mine_vein_entity(&mut world, miner.player, miner.tool, vein_entity, t0)
        .expect("應成功開採 Spawner 礦脈節點");
    assert!(out.depleted);
    assert_eq!(world.get::<Item>(vein_entity).unwrap().amount, 0);

    // 耗盡後再次開採應拒絕
    let depleted_err = mine_vein_entity(&mut world, miner.player, miner.tool, vein_entity, t0)
        .expect_err("耗盡礦脈節點不得再採");
    assert!(matches!(depleted_err, MiningError::VeinDepleted { .. }));

    // 執行 spawner_tick_at：先清理已耗盡槽位並啟動 5 秒冷卻，再於 5 秒後重生新礦脈
    spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
    assert_eq!(
        world
            .get::<SpawnerComponent>(spawner_entity)
            .unwrap()
            .active_entities
            .iter()
            .filter_map(|s| s.entity)
            .count(),
        0
    );

    spawner_tick_at(&mut world, t0 + Duration::from_secs(6));
    let respawned_vein = world
        .get::<SpawnerComponent>(spawner_entity)
        .unwrap()
        .active_entities
        .iter()
        .find_map(|s| s.entity)
        .expect("冷卻到期後 Spawner 應重生礦脈資源節點");
    assert_ne!(respawned_vein, vein_entity);
    assert_eq!(world.get::<Item>(respawned_vein).unwrap().amount, 1);
}

#[test]
fn mining_rejects_non_mineable_terrain_out_of_range_and_invalid_state() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 600, 600, 0)
        .with_tile(0, 501, 500, grass_column())
        .with_tile(0, 510, 500, mountain_column());

    let mut world = setup_world_with_terrain(terrain);
    let miner = spawn_miner_with_backpack(
        &mut world,
        SessionId(6),
        100.0,
        500.0,
        500.0,
        ITEM_ID_PICKAXE,
    );
    let now = Instant::now();

    // 1. 非可採礦草地座標安全拒絕
    let err_grass = mine_terrain_location(&mut world, miner.player, miner.tool, 501, 500, 0, now)
        .expect_err("草地座標應被拒絕");
    assert_eq!(err_grass, MiningError::InvalidTerrain);
    assert_eq!(
        world.get::<Item>(miner.tool).unwrap().durability,
        50,
        "地形拒絕時不得損耗工具耐久"
    );

    // 2. 超距安全拒絕
    let err_range = mine_terrain_location(&mut world, miner.player, miner.tool, 510, 500, 0, now)
        .expect_err("超距山壁座標應被拒絕");
    assert!(matches!(err_range, MiningError::OutOfRange { .. }));

    // 3. 取消 0x6C 游標安全結束
    let cancel_res = attempt_mine_selection(
        &mut world,
        miner.player,
        miner.tool,
        TargetSelection::Cancelled,
        now,
    )
    .expect("取消游標不應回傳錯誤");
    assert!(cancel_res.is_none());

    // 4. 麻痺／封鎖狀態安全拒絕
    world.entity_mut(miner.player).insert(ActionLock {
        paralyzed: true,
        frozen: false,
    });
    let err_locked =
        begin_mining(&mut world, miner.player, miner.tool).expect_err("麻痺狀態應安全拒絕採礦");
    assert!(matches!(err_locked, MiningError::InvalidPlayerState(_)));
}
