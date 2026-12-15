//! T-01-25 單元測試：NPC 商店買／賣清單組裝與下發驗證

use std::net::SocketAddr;

use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::ecs::components::{Item, Mobile, Tag, Transform};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::components::VendorShopContainers;
use ardor_uo::core::ecs::systems::vendor::{
    VendorInventoryComponent, VendorListEntry, VendorPreset, build_buy_list, build_sell_list,
    ensure_vendor_shop_containers, player_carried_gold,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{
    ITEM_ID_VENDOR_SHOP_CONTAINER, ItemLocation, PlayerEquipment, VENDOR_BUY_FALLBACK_MSG,
    VENDOR_BUY_GUMP_ID, build_vendor_buy_packet, build_vendor_sell_packet, handle_use_item, layer,
};
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, NetToEcsCommand, NetToEcsSender, SessionId, create_network_bridge,
    process_network_commands_in_world,
};
use ardor_uo::network::codec::{SellItemEntry, UoPacket};

fn setup_world() -> (World, NetToEcsSender) {
    let mut world = World::new();
    world.insert_resource(EntityMappingManager::new());
    let (sender, bridge) = create_network_bridge(64, 64);
    world.insert_resource(bridge);
    (world, sender)
}

fn spawn_player_with_backpack(
    world: &mut World,
    sender: &NetToEcsSender,
    player_serial: u32,
    x: u16,
    y: u16,
) -> (SessionId, Entity, Entity, mpsc::Receiver<EcsToNetEvent>) {
    let sid = sender.allocate_session_id();
    let (out_tx, out_rx) = sender.create_outbound_channel();
    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
    sender
        .try_send(NetToEcsCommand::SessionConnected {
            session_id: sid,
            addr,
            outbound_tx: out_tx,
        })
        .expect("註冊命令應成功");
    sender
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id: sid,
            account: format!("acc{player_serial}"),
            character_name: format!("P{player_serial}"),
            player_serial,
            player_entity_id: u64::from(player_serial),
            x,
            y,
            z: 0,
            map_id: 0,
            facing: 0,
            profile: Box::default(),
        })
        .expect("進世界命令應成功");
    process_network_commands_in_world(world);

    let player = world
        .resource::<EntityMappingManager>()
        .get_entity(player_serial)
        .expect("應有玩家實體");
    let bp = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        .expect("應有玩家背包");

    (sid, player, bp, out_rx)
}

fn drain_events(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

#[test]
fn test_buy_list_excludes_sold_out_and_matches_vendor_stock() {
    let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
        .expect("Blacksmith preset should load");
    let sold_out_serial = inv.for_sale[0].item_serial;
    inv.for_sale[0].amount = 0;

    let buy_list = build_buy_list(&inv);
    assert!(
        buy_list.iter().all(|e| e.item_serial != sold_out_serial),
        "已售罄品項不應出現在可購買清單"
    );

    let expected: Vec<VendorListEntry> = inv
        .for_sale
        .iter()
        .filter(|e| e.amount > 0 && e.price > 0)
        .cloned()
        .collect();
    assert_eq!(buy_list, expected);

    let packet = build_vendor_buy_packet(0x0000_1234, &inv);
    match packet {
        UoPacket::OpenBuyWindow {
            container_serial,
            items,
        } => {
            assert_eq!(container_serial, 0x0000_1234);
            assert_eq!(items.len(), expected.len());
            for (pkt_entry, exp_entry) in items.iter().zip(expected.iter()) {
                assert_eq!(
                    pkt_entry.price,
                    i32::try_from(exp_entry.price).unwrap_or(i32::MAX)
                );
                assert_eq!(pkt_entry.desc, "");
            }
        }
        other => panic!("預期 OpenBuyWindow，實際收到 {other:?}"),
    }
}

#[test]
fn test_sell_list_matches_player_backpack_and_vendor_buy_prices() {
    let (mut world, sender) = setup_world();
    let (_sid, player, bp, _rx) = spawn_player_with_backpack(&mut world, &sender, 0xD3, 1495, 1628);

    let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
        .expect("Blacksmith preset should load");
    let buyable_id = inv.buy_prices[0].0;
    let buyable_price = inv.buy_prices[0].1;

    // 1. 背包內可售物品（有註冊序號）
    let sellable_item = world
        .spawn((
            Item {
                item_id: buyable_id,
                amount: 3,
                weight: 6,
                name: "Dagger".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    let sellable_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(sellable_item);

    // 2. 商人不收購的物品
    let non_buyable = world
        .spawn((
            Item {
                item_id: 0x9999,
                amount: 1,
                weight: 1,
                name: "Trash".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity(non_buyable);

    // 3. 未註冊序號的可售物品（應略過）
    let unregistered = world
        .spawn((
            Item {
                item_id: buyable_id,
                amount: 2,
                weight: 4,
                name: "Unregistered".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();

    world.get_mut::<Container>(bp).unwrap().items.extend([
        sellable_item,
        non_buyable,
        unregistered,
    ]);

    let sell_list = build_sell_list(&world, player, &inv);
    assert_eq!(
        sell_list,
        vec![VendorListEntry {
            item_serial: sellable_serial,
            item_id: buyable_id,
            amount: 3,
            weight: 6,
            price: buyable_price,
        }]
    );

    let packet = build_vendor_sell_packet(&world, player, 0x0000_5678, &inv);
    match packet {
        UoPacket::VendorSellList {
            vendor_serial,
            items,
        } => {
            assert_eq!(vendor_serial, 0x0000_5678);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].item_serial, sellable_serial);
            assert_eq!(items[0].item_id, buyable_id);
            assert_eq!(items[0].amount, 3);
            assert_eq!(items[0].weight, 6);
            assert_eq!(items[0].price, buyable_price);
        }
        other => panic!("預期 VendorSellList，實際收到 {other:?}"),
    }
}

#[test]
fn test_vendor_speech_and_double_click_dispatch_consistent_lists() {
    let (mut world, sender) = setup_world();
    let (sid, player, bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xD4, 1495, 1628);
    drain_events(&mut rx);

    let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
        .expect("Blacksmith preset should load");
    let sold_out_serial = inv.for_sale[1].item_serial;
    inv.for_sale[1].amount = 0;
    let expected_buy = build_buy_list(&inv);

    let buyable_id = inv.buy_prices[0].0;
    let buyable_price = inv.buy_prices[0].1;
    let dagger = world
        .spawn((
            Item {
                item_id: buyable_id,
                amount: 2,
                weight: 4,
                name: "Dagger".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    let dagger_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(dagger);
    world.get_mut::<Container>(bp).unwrap().items.push(dagger);

    let vendor = world
        .spawn((
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
            Mobile::default(),
            Tag::new("Blacksmith"),
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor);
    let links = ensure_vendor_shop_containers(&mut world, vendor)
        .expect("應建立商人 0x1A/0x1B 購買層容器");

    // 1. 雙擊商人 -> 0x2E(0x0E75) -> 0x25(逆序) -> 0x3C -> 0x74 -> 可選 0x24(最後)
    handle_use_item(&mut world, sid, 0xD4, vendor_serial | 0x8000_0000);
    let dbl_evs = drain_events(&mut rx);
    let equip_idx = dbl_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                    item_serial,
                    item_id,
                    layer: layer::SHOP_BUY,
                    parent_serial,
                    ..
                }) if *item_serial == links.shop_buy_serial
                    && *item_id == ITEM_ID_VENDOR_SHOP_CONTAINER
                    && *parent_serial == vendor_serial
            )
        })
        .expect("雙擊應先下發 0x2E 0x1A 容器");
    let add_items: Vec<(usize, u16)> = dbl_evs
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info))
                if info.container == links.shop_buy_serial =>
            {
                Some((i, info.item_id))
            }
            _ => None,
        })
        .collect();
    assert_eq!(add_items.len(), expected_buy.len());
    assert!(add_items.iter().all(|(i, _)| *i > equip_idx));
    assert_eq!(
        add_items.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
        expected_buy.iter().rev().map(|e| e.item_id).collect::<Vec<_>>()
    );
    let content_idx = dbl_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items })
                    if items.len() == expected_buy.len()
                        && items.iter().enumerate().all(|(idx, it)| {
                            it.container == links.shop_buy_serial
                                && it.x == (idx as u16) + 1
                                && it.y == 1
                        })
            )
        })
        .expect("應下發 0x3C ContainerContent 且 container=layer container");
    let buy_idx = dbl_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
                    container_serial,
                    items,
                }) if *container_serial == links.shop_buy_serial
                    && items.len() == expected_buy.len()
                    && items.iter().zip(expected_buy.iter().rev()).all(|(p, exp)| {
                        p.price == i32::try_from(exp.price).unwrap_or(i32::MAX) && p.desc.is_empty()
                    })
            )
        })
        .expect("應下發 0x74 OpenBuyWindow");
    let display_idx = dbl_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, gump_id })
                    if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        })
        .expect("可選 0x24 應於 0x74 之後發送");
    assert!(content_idx < buy_idx && buy_idx < display_idx);

    // 2. 語音 "vendor buy" -> 下發 0x3C -> 0x74 -> 可選 0x24
    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: sid,
            speaker_serial: 0xD4,
            speech_type: 0,
            hue: 0x34,
            font: 3,
            language: String::new(),
            text: "vendor buy".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("發送 vendor buy 失敗");
    process_network_commands_in_world(&mut world);
    let buy_evs = drain_events(&mut rx);
    assert!(buy_evs.iter().any(|e| matches!(
        e,
        EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
            container_serial,
            items,
        }) if *container_serial == links.shop_buy_serial
            && items.len() == expected_buy.len()
            && expected_buy.iter().all(|exp| exp.item_serial != sold_out_serial)
    )));

    // 3. 語音 "vendor sell" -> 下發 0x9E VendorSellList（僅含背包可售物品）
    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: sid,
            speaker_serial: 0xD4,
            speech_type: 0,
            hue: 0x34,
            font: 3,
            language: String::new(),
            text: "vendor sell".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("發送 vendor sell 失敗");
    process_network_commands_in_world(&mut world);
    let sell_evs = drain_events(&mut rx);
    let sell_items = sell_evs
        .iter()
        .find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::VendorSellList {
                vendor_serial: vs,
                items,
            }) if *vs == vendor_serial => Some(items),
            _ => None,
        })
        .expect("應下發 0x9E VendorSellList");
    assert_eq!(sell_items.len(), 1);
    assert_eq!(sell_items[0].item_serial, dagger_serial);
    assert_eq!(sell_items[0].item_id, buyable_id);
    assert_eq!(sell_items[0].amount, 2);
    assert_eq!(sell_items[0].weight, 4);
    assert_eq!(sell_items[0].price, buyable_price);
}

#[test]
fn test_player_sell_settlement_updates_gold_backpack_and_vendor_stock() {
    let (mut world, sender) = setup_world();
    let (sid, player, bp, mut rx) = spawn_player_with_backpack(&mut world, &sender, 0xE1, 100, 100);
    let (_other_sid, other_player, other_bp, _other_rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xE2, 100, 100);

    let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
        .expect("Blacksmith preset should load");
    // Dagger (0x0F51): initial=15, max=20, buy_back=10
    let vendor_entity = world
        .spawn((
            Mobile::default(),
            Transform {
                position: Vec3::new(102.0, 100.0, 0.0),
                map_id: 0,
                ..Transform::default()
            },
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor_entity);

    // 玩家持有可出售的 Dagger x2
    let dagger = world
        .spawn((
            Item {
                item_id: 0x0F51,
                amount: 2,
                weight: 4,
                name: "Dagger".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    let dagger_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(dagger);
    world.get_mut::<Container>(bp).unwrap().add_item(dagger, 4);

    // 玩家持有商人不收購的雜物
    let trash = world
        .spawn((
            Item {
                item_id: 0x9999,
                amount: 1,
                weight: 1,
                name: "Trash".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    let trash_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(trash);
    world.get_mut::<Container>(bp).unwrap().add_item(trash, 1);

    // 他人背包中的 Dagger（偽造非持有物品）
    let foreign_dagger = world
        .spawn((
            Item {
                item_id: 0x0F51,
                amount: 1,
                weight: 2,
                name: "Foreign Dagger".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack {
                owner: other_player,
            },
        ))
        .id();
    let foreign_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(foreign_dagger);
    world
        .get_mut::<Container>(other_bp)
        .unwrap()
        .add_item(foreign_dagger, 2);

    let initial_gold = player_carried_gold(&world, player);
    let _ = drain_events(&mut rx);

    sender
        .try_send(NetToEcsCommand::PlayerSellItems {
            session_id: sid,
            player_serial: 0xE1,
            vendor_serial,
            items: vec![
                SellItemEntry {
                    item_serial: dagger_serial,
                    amount: 2,
                },
                SellItemEntry {
                    item_serial: trash_serial,
                    amount: 1,
                },
                SellItemEntry {
                    item_serial: foreign_serial,
                    amount: 1,
                },
            ],
        })
        .expect("發送 PlayerSellItems 失敗");
    process_network_commands_in_world(&mut world);

    // 1. Dagger 已自玩家背包移除，金幣等額增加 20
    assert_eq!(player_carried_gold(&world, player), initial_gold + 20);
    assert!(!world.get::<Container>(bp).unwrap().items.contains(&dagger));
    assert!(world.get::<Item>(dagger).is_none());

    // 2. Vendor 庫存更新 15 -> 17
    let vendor_inv = world
        .get::<VendorInventoryComponent>(vendor_entity)
        .expect("商人應保有庫存元件");
    assert_eq!(vendor_inv.query_stock(0x0F51), Some((17, 20)));

    // 3. 非收購品項與他人物品未被移除或計價
    assert!(world.get::<Container>(bp).unwrap().items.contains(&trash));
    assert!(
        world
            .get::<Container>(other_bp)
            .unwrap()
            .items
            .contains(&foreign_dagger)
    );
    let _ = drain_events(&mut rx);
}

#[test]
fn test_missing_layer_containers_suppress_0x24_and_0x74_and_emit_fallback() {
    let (mut world, sender) = setup_world();
    let (sid, _player, _bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xE9, 1495, 1628);
    drain_events(&mut rx);

    let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
        .expect("Blacksmith preset should load");
    let vendor = world
        .spawn((
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
            Mobile::default(),
            Tag::new("Blacksmith"),
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor);
    assert!(world.get::<VendorShopContainers>(vendor).is_none());

    handle_use_item(&mut world, sid, 0xE9, vendor_serial | 0x8000_0000);
    let evs = drain_events(&mut rx);
    assert!(
        !evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(
                UoPacket::ContainerOpen { .. }
                    | UoPacket::OpenBuyWindow { .. }
                    | UoPacket::ContainerContent { .. }
            )
        )),
        "缺失層容器不得下發 0x24/0x74/0x3C"
    );
    assert!(
        evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text == VENDOR_BUY_FALLBACK_MSG
        )),
        "缺失層容器應下發 E3A 回退提示訊息"
    );
}
