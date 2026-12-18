use std::time::Instant;

use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::carpentry::CARPENTRY_GUMP_ID;
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::ship::ShipDeedComponent;
use ardor_uo::core::ecs::systems::spellbook::SpellbookComponent;
use ardor_uo::core::ecs::systems::tailoring::TAILORING_GUMP_ID;
use ardor_uo::core::ecs::systems::teleport::MapRegistryResource;
use ardor_uo::core::ecs::systems::teleporter_triggers::{
    TeleporterTriggerRegistry, apply_teleporter_triggers_from_str, process_teleporter_triggers_at,
};
use ardor_uo::core::ecs::systems::virtues::{CLASSICUO_VIRTUE_REQUEST_GUMP_ID, VIRTUE_GUMP_ID};
use ardor_uo::core::ecs::systems::world_objects::{
    DoorComponent, MOONGATE_GUMP_ID, MoongateComponent, MoongateCooldowns,
};
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::item_network::{
    Banker, ItemLocation, SignComponent, handle_use_item, send_visible_ground_items,
};
use ardor_uo::core::map::{MapFacet, MapRegistry};
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, NetToEcsCommand, SessionId, SessionLink, UoAppearance, create_network_bridge,
    process_network_commands_in_world,
};
use ardor_uo::core::world_deco_loader::{PUBLIC_MOONGATE_ITEM_ID, import_decoration_str};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::{ShipFacing, ShipType};

fn setup_player_in_world(
    x: f32,
    y: f32,
    map_id: u8,
) -> (
    World,
    ardor_uo::core::network_bridge::NetToEcsSender,
    mpsc::Receiver<EcsToNetEvent>,
    SessionId,
    Entity,
    u32,
) {
    let mut world = World::new();
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<MoongateCooldowns>();

    let (sender, mut bridge) = create_network_bridge(64, 64);
    let session_id = SessionId(100);
    let (out_tx, out_rx) = mpsc::channel(64);
    let addr = "127.0.0.1:2593".parse().expect("valid socket addr");
    bridge.register_session(session_id, addr, out_tx);

    let player_serial = 0x0000_0042;
    let player_entity = world
        .spawn((
            Player {
                character_name: "Tester".to_string(),
                ..Player::default()
            },
            Transform::new(Vec3::new(x, y, 0.0), map_id, 0),
            UoAppearance::default(),
            Inventory::default(),
            SessionLink {
                session_id,
                player_serial,
                persistent_entity_id: 1,
            },
            NetworkSerial::new(player_serial),
        ))
        .id();

    let backpack_entity = world
        .spawn((
            Item::new(0x0E75, "Backpack"),
            Container::default(),
            ItemLocation::Backpack {
                owner: player_entity,
            },
        ))
        .id();
    let bp_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(backpack_entity);
    world
        .entity_mut(backpack_entity)
        .insert(NetworkSerial::new(bp_serial));

    assert!(
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player_entity, player_serial)
    );

    bridge.bind_player_entity(
        session_id,
        player_entity,
        "tester".to_string(),
        "Tester".to_string(),
        player_serial,
        1,
    );
    world.insert_resource(bridge);

    (
        world,
        sender,
        out_rx,
        session_id,
        player_entity,
        player_serial,
    )
}

fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            out.push(pkt);
        }
    }
    out
}

#[test]
fn deco_loader_spawns_moongate_door_sign_banker_with_serial_and_triggers_gump() {
    let (mut world, _sender, mut out_rx, session_id, _player_entity, player_serial) =
        setup_player_in_world(1336.0, 1998.0, 0);

    let assets =
        AssetManager::from_memory_terrain(MemoryTerrain::new().with_flat_map(0, 256, 256, 0));
    let cfg = "\
Map 0
PublicMoongate (1336, 1997, 0)
Door 0x06A5 (1338, 1997, 0)
Sign 0x0E3A (1339, 1997, 0) \"Britain Gate\"
Banker (1340, 1997, 0)
";
    let report = import_decoration_str(&mut world, assets.as_ref(), cfg, 0);
    assert_eq!(report.spawned, 4);

    // 驗證月門擁有 MoongateComponent、ItemLocation::Ground 與 NetworkSerial
    let mut moongate_q =
        world.query::<(Entity, &MoongateComponent, &ItemLocation, &NetworkSerial)>();
    let (_gate_entity, gate_comp, gate_loc, gate_serial) = moongate_q
        .iter(&world)
        .next()
        .expect("應生成含 MoongateComponent 與 NetworkSerial 的月門");
    assert!(gate_comp.is_public);
    assert_eq!(*gate_loc, ItemLocation::Ground);
    assert_ne!(gate_serial.serial, 0);
    // ClassicUO 以序列號高位判定 Item；落在 Mobile 區間會完全看不到
    assert!(
        (0x4000_0000..0x8000_0000).contains(&gate_serial.serial),
        "月門序列號必須位於 Item 區間: 0x{:08X}",
        gate_serial.serial
    );
    let gate_serial_val = gate_serial.serial;

    // 驗證 Door / Sign / Banker 皆已補齊對應組件與網路序號
    assert!(
        world
            .query::<(&DoorComponent, &NetworkSerial)>()
            .iter(&world)
            .next()
            .is_some()
    );
    assert!(
        world
            .query::<(&SignComponent, &NetworkSerial)>()
            .iter(&world)
            .next()
            .is_some()
    );
    assert!(
        world
            .query::<(&Banker, &Mobile, &NetworkSerial)>()
            .iter(&world)
            .next()
            .is_some()
    );

    // 玩家視野同步應下發月門 WorldItem(0x1A)
    send_visible_ground_items(&mut world, session_id, 1336, 1998, 0);
    let pkts = drain_packets(&mut out_rx);
    assert!(pkts.iter().any(|p| matches!(
        p,
        UoPacket::WorldItem { item_id, serial, light, .. }
            if *item_id == PUBLIC_MOONGATE_ITEM_ID && *serial == gate_serial_val && *light == 29
    )));

    // 雙擊月門應開啟公共月門選單 Gump（含底圖與文字索引）
    handle_use_item(&mut world, session_id, player_serial, gate_serial_val);
    let pkts = drain_packets(&mut out_rx);
    let gump = pkts
        .iter()
        .find_map(|p| match p {
            UoPacket::GenericGump {
                gump_id,
                layout,
                text_lines,
                ..
            } if *gump_id == MOONGATE_GUMP_ID => Some((layout, text_lines)),
            _ => None,
        })
        .expect("應下發公共月門選單 Gump");
    assert!(gump.0.contains("{ resizepic "), "Gump 應含底圖");
    assert!(
        !gump.0.contains("公共月門"),
        "中文字串不可直接寫在 layout 內"
    );
    assert!(
        gump.1
            .iter()
            .any(|line| line.contains("公共月門") && line.contains("費盧卡 Felucca")),
        "text_lines 應含當前大陸中英雙文標題"
    );
    assert!(gump.1.len() >= 3, "text_lines 應含標題、目前位置與目的地");
}

#[test]
fn teleporter_toml_loads_britain_sewers_and_teleports_player() {
    let (mut world, _sender, _out_rx, _session_id, player_entity, _player_serial) =
        setup_player_in_world(1296.0, 1080.0, 0);

    world.insert_resource(MapRegistryResource(MapRegistry::default()));
    let toml_content = include_str!("../data/world/felucca/teleporters.toml");
    let outcome = apply_teleporter_triggers_from_str(&mut world, toml_content)
        .expect("data/world/felucca/teleporters.toml 應可正常解析");
    assert_eq!(outcome.duplicates, 0);
    assert!(outcome.registered >= 2);
    assert!(world.resource::<TeleporterTriggerRegistry>().len() >= 2);

    let t0 = Instant::now();
    process_teleporter_triggers_at(&mut world, t0);

    let tr = world
        .get::<Transform>(player_entity)
        .expect("玩家應保有 Transform");
    assert_eq!(tr.map_id, 0);
    assert_eq!(tr.position.x.round() as i32, 5588);
    assert_eq!(tr.position.y.round() as i32, 630);
    let _ = MapFacet::Felucca;
}

#[test]
fn classicuo_paperdoll_virtue_0x01cd_and_spellbook_0x27_dispatch_work() {
    let (mut world, sender, mut out_rx, session_id, player_entity, player_serial) =
        setup_player_in_world(1500.0, 1500.0, 0);

    // 放一本未預先掛載 SpellbookComponent 的法術書進玩家背包
    let book_entity = world
        .spawn((
            Item::new(0x0EFA, "Spellbook"),
            ItemLocation::Backpack {
                owner: player_entity,
            },
        ))
        .id();
    let book_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(book_entity);
    world
        .entity_mut(book_entity)
        .insert(NetworkSerial::new(book_serial));
    if let Some(mut inv) = world.get_mut::<Inventory>(player_entity) {
        inv.items.push(book_entity);
    }

    // 1. ClassicUO 紙娃娃美德圖標 (0xB1 gump_id = 0x01CD)
    sender
        .try_send(NetToEcsCommand::PlayerGumpResponse {
            session_id,
            player_serial,
            serial: player_serial,
            gump_id: CLASSICUO_VIRTUE_REQUEST_GUMP_ID,
            button_id: 1,
            switches: Vec::new(),
            text_entries: Vec::new(),
        })
        .expect("enqueue virtue gump request");

    // 2. 0x12/0x43 開啟法術書
    sender
        .try_send(NetToEcsCommand::OpenSpellbook {
            session_id,
            player_serial,
        })
        .expect("enqueue open spellbook");

    process_network_commands_in_world(&mut world);
    let pkts = drain_packets(&mut out_rx);

    assert!(
        pkts.iter().any(|p| matches!(
            p,
            UoPacket::GenericGump { gump_id, .. } if *gump_id == VIRTUE_GUMP_ID
        )),
        "0xB1 gump_id=0x01CD 應下發 VIRTUE_GUMP_ID"
    );
    assert!(
        pkts.iter().any(|p| matches!(
            p,
            UoPacket::SpellbookContent { book_serial: s, .. } if *s == book_serial
        )),
        "0x12/0x43 應自動補掛並下發 SpellbookContent"
    );
    assert!(world.get::<SpellbookComponent>(book_entity).is_some());
}

#[test]
fn double_click_ship_deed_carpentry_and_tailoring_tools_dispatch_correctly() {
    let (mut world, _sender, mut out_rx, session_id, player_entity, player_serial) =
        setup_player_in_world(1500.0, 1500.0, 0);

    // 船契
    let deed_entity = world
        .spawn((
            Item::new(0x14F2, "Small Ship Deed"),
            ItemLocation::Backpack {
                owner: player_entity,
            },
            ShipDeedComponent {
                ship_type: ShipType::SmallDragon,
                preferred_facing: ShipFacing::North,
                bound_owner_serial: Some(player_serial),
            },
        ))
        .id();
    let deed_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(deed_entity);
    world
        .entity_mut(deed_entity)
        .insert(NetworkSerial::new(deed_serial));

    handle_use_item(&mut world, session_id, player_serial, deed_serial);
    let pkts = drain_packets(&mut out_rx);
    assert!(
        pkts.iter()
            .any(|p| matches!(p, UoPacket::TargetRequest { .. })),
        "雙擊船契應下發 0x6C 放置游標"
    );

    // 木工鋸子 (0x1034)
    let mut saw_item = Item::new(0x1034, "Saw");
    saw_item.durability = 50;
    saw_item.max_durability = 50;
    let saw_entity = world
        .spawn((
            saw_item,
            ItemLocation::Backpack {
                owner: player_entity,
            },
        ))
        .id();
    let saw_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(saw_entity);
    world
        .entity_mut(saw_entity)
        .insert(NetworkSerial::new(saw_serial));
    if let Some(mut inv) = world.get_mut::<Inventory>(player_entity) {
        inv.items.push(saw_entity);
    }

    handle_use_item(&mut world, session_id, player_serial, saw_serial);
    let pkts = drain_packets(&mut out_rx);
    assert!(
        pkts.iter().any(|p| matches!(
            p,
            UoPacket::GenericGump { gump_id, .. } if *gump_id == CARPENTRY_GUMP_ID
        )),
        "雙擊木工鋸子應開啟 CARPENTRY_GUMP_ID"
    );

    // 裁縫針線包 (0x0F9D)
    let sewing_entity = world
        .spawn((
            Item::new(0x0F9D, "Sewing Kit"),
            ItemLocation::Backpack {
                owner: player_entity,
            },
        ))
        .id();
    let sewing_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(sewing_entity);
    world
        .entity_mut(sewing_entity)
        .insert(NetworkSerial::new(sewing_serial));
    if let Some(mut inv) = world.get_mut::<Inventory>(player_entity) {
        inv.items.push(sewing_entity);
    }

    handle_use_item(&mut world, session_id, player_serial, sewing_serial);
    let pkts = drain_packets(&mut out_rx);
    assert!(
        pkts.iter().any(|p| matches!(
            p,
            UoPacket::GenericGump { gump_id, .. } if *gump_id == TAILORING_GUMP_ID
        )),
        "雙擊裁縫針線包應開啟 TAILORING_GUMP_ID"
    );
}
