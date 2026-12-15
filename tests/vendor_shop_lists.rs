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
    EcsToNetEvent, NetToEcsCommand, NetToEcsSender, SessionId, UoAppearance,
    create_network_bridge, process_network_commands_in_world,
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
            UoAppearance {
                body_type: 400,
                ..Default::default()
            },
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

    // 2. 語音 "vendor buy" -> 下發 0x3C -> 0x74 -> 0x24（0x24 置於最後）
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
    let voice_content_idx = buy_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items })
                    if items.len() == expected_buy.len()
                        && items.iter().all(|it| it.container == links.shop_buy_serial)
            )
        })
        .expect("語音 buy 應下發 0x3C ContainerContent");
    let voice_buy_idx = buy_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
                    container_serial,
                    items,
                }) if *container_serial == links.shop_buy_serial
                    && items.len() == expected_buy.len()
                    && expected_buy.iter().all(|exp| exp.item_serial != sold_out_serial)
            )
        })
        .expect("語音 buy 應下發 0x74 OpenBuyWindow");
    let voice_display_idx = buy_evs
        .iter()
        .position(|e| {
            matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, gump_id })
                    if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        })
        .expect("語音 buy 應下發 0x24 ContainerOpen");
    assert!(voice_content_idx < voice_buy_idx && voice_buy_idx < voice_display_idx);
    assert_eq!(voice_display_idx, buy_evs.len() - 1, "語音 buy 0x24 必須置於最後");
    assert_eq!(
        buy_evs
            .iter()
            .filter(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. })))
            .count(),
        1,
        "語音 buy 不得重複下發 0x24"
    );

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

#[derive(Default)]
struct SimulatedClientBuyState {
    equipped_layers: std::collections::HashMap<(u32, u8), u32>,
    container_items: std::collections::HashMap<u32, Vec<ardor_uo::network::codec::ContainerItemInfo>>,
    buy_prices: std::collections::HashMap<u32, Vec<i32>>,
    gump_opens: Vec<Result<Vec<(u16, i32)>, String>>,
}

impl SimulatedClientBuyState {
    fn apply(&mut self, pkt: &UoPacket) {
        match pkt {
            UoPacket::EquipUpdate {
                item_serial,
                layer: eq_layer,
                parent_serial,
                ..
            } => {
                self.equipped_layers
                    .insert((*parent_serial, *eq_layer), *item_serial);
                self.container_items.entry(*item_serial).or_default();
            }
            UoPacket::AddToContainer(info) => {
                // ClassicUO 對非 0x2AF8 容器（含 0x0E75）以尾插 PushToBack 建置串列
                self.container_items
                    .entry(info.container)
                    .or_default()
                    .push(info.clone());
            }
            UoPacket::ContainerContent { items } => {
                // 0x3C 只有在 items 非空時才能辨識 items[0].container；空 0x3C 無 container_serial
                if let Some(first) = items.first() {
                    let container_serial = first.container;
                    let list = self.container_items.entry(container_serial).or_default();
                    list.clear();
                    list.extend(items.iter().cloned());
                }
            }
            UoPacket::DeleteObject { serial } => {
                self.equipped_layers.retain(|_, v| v != serial);
                self.container_items.remove(serial);
                for items in self.container_items.values_mut() {
                    items.retain(|it| it.serial != *serial);
                }
            }
            UoPacket::OpenBuyWindow {
                container_serial,
                items,
            } => {
                self.buy_prices.insert(
                    *container_serial,
                    items.iter().map(|e| e.price).collect(),
                );
            }
            UoPacket::ContainerOpen { serial, gump_id } if *gump_id == VENDOR_BUY_GUMP_ID => {
                let Some(&buy_serial) = self.equipped_layers.get(&(*serial, layer::SHOP_BUY)) else {
                    self.gump_opens.push(Err("NRE: missing layer 0x1A".to_string()));
                    return;
                };
                let Some(&restock_serial) =
                    self.equipped_layers.get(&(*serial, layer::SHOP_BUY_RESTOCK))
                else {
                    self.gump_opens.push(Err("NRE: missing layer 0x1B".to_string()));
                    return;
                };
                let prices = self.buy_prices.get(&buy_serial).cloned().unwrap_or_default();
                let buy_items = self
                    .container_items
                    .get(&buy_serial)
                    .cloned()
                    .unwrap_or_default();
                let mut cols = Vec::new();
                // ClassicUO 非 0x2AF8 容器從尾端反讀 price，使 price[0] 對應最末筆
                let total_buy = buy_items.len();
                for (idx, item) in buy_items.iter().enumerate() {
                    let price_idx = total_buy.saturating_sub(1 + idx);
                    let price = prices.get(price_idx).copied().unwrap_or(0);
                    cols.push((item.item_id, price));
                }
                if let Some(restock_items) = self.container_items.get(&restock_serial) {
                    for item in restock_items {
                        cols.push((item.item_id, 0));
                    }
                }
                self.gump_opens.push(Ok(cols));
            }
            _ => {}
        }
    }
}

#[test]
fn test_cardg_0x1b_restock_cleared_before_0x24_yields_exact_3_columns_and_prices() {
    use ardor_uo::core::ecs::systems::vendor::{
        VendorInventoryComponent, VendorListEntry,
    };
    use ardor_uo::core::item_network::sync_vendor_shop_containers_to_player;
    // 測試樣本：0x1A items 7431/7432/7433 -> item_id 7028/5049/3921，價格 123/55/21
    let samples = [
        (7431u32, 7028u16, 123u32),
        (7432u32, 5049u16, 55u32),
        (7433u32, 3921u16, 21u32),
    ];

    let (mut world, sender) = setup_world();
    let (sid, player, _bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xF8, 1495, 1628);
    drain_events(&mut rx);

    let mut inv = VendorInventoryComponent::new();
    for (serial, item_id, price) in samples {
        inv.for_sale.push(VendorListEntry {
            item_serial: serial,
            item_id,
            amount: 5,
            weight: 1,
            price,
        });
        inv.max_stocks.insert(serial, 10);
    }

    let vendor = world
        .spawn((
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
            Mobile::default(),
            UoAppearance {
                body_type: 400,
                ..Default::default()
            },
            Tag::new("Blacksmith"),
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor);
    let links = ensure_vendor_shop_containers(&mut world, vendor)
        .expect("應建立商人 0x1A/0x1B 層容器");

    // 1. Pre-fix 對照：先同步 0x1A 與 0x1B（含 3 筆 0x1B 子商品），若未清空 0x1B 直接發空 0x3C + 0x74 + 0x24 會產出 6 欄（含 3 筆 0 元 restock）
    let pre_sync = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
        .expect("前置同步應成功");
    assert_eq!(pre_sync.equip_packets_sent, 2);
    assert_eq!(pre_sync.item_packets_sent, 6);
    let pre_pkts: Vec<UoPacket> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect();
    let mut pre_client = SimulatedClientBuyState::default();
    for pkt in &pre_pkts {
        pre_client.apply(pkt);
    }
    assert_eq!(
        pre_client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(3),
        "前置同步應使客戶端 0x1B 持有 3 筆子商品"
    );
    // 模擬未清除 0x1B（即使插入空 0x3C 也無 container_serial 可清 0x1B）直接開啟 0x24
    let pre_win = ardor_uo::core::item_network::build_vendor_buy_window_packets_with_options(
        &world,
        vendor,
        vendor_serial,
        links.shop_buy_serial,
        true,
    )
    .expect("應組裝購買視窗封包");
    pre_client.apply(&pre_win.buy_content);
    pre_client.apply(&UoPacket::ContainerContent { items: Vec::new() });
    pre_client.apply(&pre_win.buy_list);
    pre_client.apply(
        pre_win
            .display_buy_list
            .as_ref()
            .expect("應包含 0x24 ContainerOpen"),
    );
    assert_eq!(
        pre_client.gump_opens,
        vec![Ok(vec![
            (7028, 123),
            (5049, 55),
            (3921, 21),
            (3921, 0),
            (5049, 0),
            (7028, 0),
        ])],
        "未清空 0x1B 且空 0x3C 無法清特定容器時，0x24 會產出 6 欄（含 3 筆 0 元 restock）"
    );

    // 2. Post-fix 實機路徑：在客戶端 0x1B 已含 3 筆子商品狀態下雙擊商人（open_vendor_buy_window -> 0x24 置末）
    let mut post_client = SimulatedClientBuyState::default();
    for pkt in &pre_pkts {
        post_client.apply(pkt);
    }
    handle_use_item(&mut world, sid, 0xF8, vendor_serial | 0x8000_0000);
    let open_pkts: Vec<UoPacket> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect();
    assert!(
        !open_pkts.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info) if info.container == links.shop_buy_restock_serial
        )),
        "禁止對 0x1B 發送 0x25 AddToContainer"
    );
    let content_idx = open_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
        .expect("應下發 0x3C");
    let buy_idx = open_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
        .expect("應下發 0x74");
    let display_idx = open_pkts
        .iter()
        .position(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        })
        .expect("應下發 0x24");
    assert!(content_idx < buy_idx && buy_idx < display_idx);
    assert_eq!(display_idx, open_pkts.len() - 1, "0x24 必須置於最後");
    assert_eq!(
        open_pkts
            .iter()
            .filter(|p| matches!(p, UoPacket::ContainerOpen { .. }))
            .count(),
        1,
        "不得重複下發 0x24（no double gump）"
    );
    match &open_pkts[buy_idx] {
        UoPacket::OpenBuyWindow {
            container_serial,
            items,
        } => {
            assert_eq!(*container_serial, links.shop_buy_serial);
            assert_eq!(
                items.iter().map(|e| e.price).collect::<Vec<_>>(),
                vec![21, 55, 123]
            );
        }
        _ => unreachable!(),
    }

    for pkt in &open_pkts {
        post_client.apply(pkt);
    }
    assert!(
        post_client
            .equipped_layers
            .contains_key(&(vendor_serial, layer::SHOP_BUY))
            && post_client
                .equipped_layers
                .contains_key(&(vendor_serial, layer::SHOP_BUY_RESTOCK)),
        "0x1A 與 0x1B 容器必須皆存在以避免 0x24 NRE"
    );
    assert_eq!(
        post_client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(0),
        "0x24 前客戶端 0x1B 子商品必須已清空"
    );
    assert_eq!(
        post_client.gump_opens,
        vec![Ok(vec![(7028, 123), (5049, 55), (3921, 21)])],
        "post-fix 0x24 應只產出 3 欄正確價格且無 NRE"
    );

    // 3. 全新未預先同步會話雙擊商人：嚴格順序 0x2E -> 0x25 -> 0x3C -> 0x74 -> 0x24，且 0x1B 永不收 0x25
    let (sid2, _player2, _bp2, mut rx2) =
        spawn_player_with_backpack(&mut world, &sender, 0xF9, 1495, 1628);
    drain_events(&mut rx2);
    handle_use_item(&mut world, sid2, 0xF9, vendor_serial | 0x8000_0000);
    let fresh_pkts: Vec<UoPacket> = drain_events(&mut rx2)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect();
    let max_equip = fresh_pkts
        .iter()
        .rposition(|p| matches!(p, UoPacket::EquipUpdate { .. }))
        .expect("應下發 0x2E");
    let min_add = fresh_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::AddToContainer(_)))
        .expect("應下發 0x25");
    let max_add = fresh_pkts
        .iter()
        .rposition(|p| matches!(p, UoPacket::AddToContainer(_)))
        .expect("應下發 0x25");
    let c_idx = fresh_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
        .expect("應下發 0x3C");
    let b_idx = fresh_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
        .expect("應下發 0x74");
    let d_idx = fresh_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::ContainerOpen { .. }))
        .expect("應下發 0x24");
    assert!(max_equip < min_add && max_add < c_idx && c_idx < b_idx && b_idx < d_idx);
    assert_eq!(d_idx, fresh_pkts.len() - 1);
    assert!(
        !fresh_pkts.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info) if info.container == links.shop_buy_restock_serial
        )),
        "全新會話亦不得對 0x1B 發送 0x25"
    );

    let mut fresh_client = SimulatedClientBuyState::default();
    for pkt in &fresh_pkts {
        fresh_client.apply(pkt);
    }
    assert_eq!(
        fresh_client.gump_opens,
        vec![Ok(vec![(7028, 123), (5049, 55), (3921, 21)])]
    );
}

#[test]
fn test_cardg_voice_buy_clears_0x1b_and_sends_0x24_last() {
    use ardor_uo::core::ecs::systems::vendor::{
        VendorInventoryComponent, VendorListEntry,
    };
    use ardor_uo::core::item_network::sync_vendor_shop_containers_to_player;
    let samples = [
        (7431u32, 7028u16, 123u32),
        (7432u32, 5049u16, 55u32),
        (7433u32, 3921u16, 21u32),
    ];

    let (mut world, sender) = setup_world();
    let (sid, player, _bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xFA, 1495, 1628);
    drain_events(&mut rx);

    let mut inv = VendorInventoryComponent::new();
    for (serial, item_id, price) in samples {
        inv.for_sale.push(VendorListEntry {
            item_serial: serial,
            item_id,
            amount: 5,
            weight: 1,
            price,
        });
        inv.max_stocks.insert(serial, 10);
    }

    let vendor = world
        .spawn((
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
            Mobile::default(),
            UoAppearance {
                body_type: 400,
                ..Default::default()
            },
            Tag::new("Blacksmith"),
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor);
    let links = ensure_vendor_shop_containers(&mut world, vendor)
        .expect("應建立商人 0x1A/0x1B 層容器");

    let pre_sync = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
        .expect("前置同步應成功");
    assert_eq!(pre_sync.equip_packets_sent, 2);
    assert_eq!(pre_sync.item_packets_sent, 6);
    let pre_pkts: Vec<UoPacket> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect();

    let mut voice_client = SimulatedClientBuyState::default();
    for pkt in &pre_pkts {
        voice_client.apply(pkt);
    }

    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: sid,
            speaker_serial: 0xFA,
            speech_type: 0,
            hue: 0x34,
            font: 3,
            language: String::new(),
            text: "buy".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("發送 voice buy 失敗");
    process_network_commands_in_world(&mut world);

    let voice_pkts: Vec<UoPacket> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect();
    assert!(
        !voice_pkts.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info) if info.container == links.shop_buy_restock_serial
        )),
        "語音 buy 禁止對 0x1B 發送 0x25 AddToContainer"
    );
    let c_idx = voice_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
        .expect("語音 buy 應下發 0x3C");
    let b_idx = voice_pkts
        .iter()
        .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
        .expect("語音 buy 應下發 0x74");
    let d_idx = voice_pkts
        .iter()
        .position(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        })
        .expect("語音 buy 應下發 0x24");
    assert!(c_idx < b_idx && b_idx < d_idx);
    assert_eq!(d_idx, voice_pkts.len() - 1, "語音 buy 0x24 必須置於最後");
    assert_eq!(
        voice_pkts
            .iter()
            .filter(|p| matches!(p, UoPacket::ContainerOpen { .. }))
            .count(),
        1,
        "語音 buy 不得重複下發 0x24"
    );

    for pkt in &voice_pkts {
        voice_client.apply(pkt);
    }
    assert_eq!(
        voice_client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(0),
        "語音 buy 0x24 前客戶端 0x1B 子商品必須已清空"
    );
    assert_eq!(
        voice_client.gump_opens,
        vec![Ok(vec![(7028, 123), (5049, 55), (3921, 21)])],
        "語音 buy 0x24 應只產出 3 欄正確價格且無 NRE"
    );
}

fn spawn_cardh_sample_vendor(world: &mut World) -> (Entity, u32, VendorShopContainers, Vec<u32>) {
    use ardor_uo::core::ecs::systems::vendor::collect_active_shop_layer_items;

    let samples = [
        (7431u32, 7028u16, 123u32),
        (7432u32, 5049u16, 55u32),
        (7433u32, 3921u16, 21u32),
    ];
    let mut inv = VendorInventoryComponent::new();
    for (serial, item_id, price) in samples {
        inv.for_sale.push(VendorListEntry {
            item_serial: serial,
            item_id,
            amount: 5,
            weight: 1,
            price,
        });
        inv.max_stocks.insert(serial, 10);
    }

    let vendor = world
        .spawn((
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
            Mobile::default(),
            UoAppearance {
                body_type: 400,
                ..Default::default()
            },
            Tag::new("Blacksmith"),
            inv,
        ))
        .id();
    let vendor_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(vendor);
    let links = ensure_vendor_shop_containers(world, vendor)
        .expect("應建立商人 0x1A/0x1B 層容器");
    let restock_serials: Vec<u32> = {
        let restock_entities =
            collect_active_shop_layer_items(world, vendor, layer::SHOP_BUY_RESTOCK);
        let mapping = world.resource::<EntityMappingManager>();
        restock_entities
            .into_iter()
            .map(|ent| mapping.get_serial(ent).expect("0x1B 子商品應有序號"))
            .collect()
    };
    assert_eq!(restock_serials.len(), 3);
    (vendor, vendor_serial, links, restock_serials)
}

fn collect_send_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    drain_events(rx)
        .into_iter()
        .filter_map(|e| match e {
            EcsToNetEvent::SendPacket(pkt) => Some(pkt),
            _ => None,
        })
        .collect()
}

fn collect_deleted_serials_sorted(pkts: &[UoPacket]) -> Vec<u32> {
    let mut deleted: Vec<u32> = pkts
        .iter()
        .filter_map(|p| match p {
            UoPacket::DeleteObject { serial } => Some(*serial),
            _ => None,
        })
        .collect();
    deleted.sort_unstable();
    deleted
}

fn assert_buy_window_packets_and_0x1d_order(
    pkts: &[UoPacket],
    vendor_serial: u32,
    links: &VendorShopContainers,
    expected_restock_deletes: &[u32],
) {
    assert!(
        !pkts.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info) if info.container == links.shop_buy_restock_serial
        )),
        "0x1B 永不得接收 0x25 AddToContainer"
    );

    let raw_deletes: Vec<u32> = pkts
        .iter()
        .filter_map(|p| match p {
            UoPacket::DeleteObject { serial } => Some(*serial),
            _ => None,
        })
        .collect();
    let mut expected_sorted = expected_restock_deletes.to_vec();
    expected_sorted.sort_unstable();
    let mut actual_sorted = raw_deletes.clone();
    actual_sorted.sort_unstable();
    assert_eq!(
        actual_sorted, expected_sorted,
        "必須精確對當前 ECS 0x1B 子商品下發去重後的 0x1D"
    );
    assert_eq!(
        raw_deletes.len(),
        expected_sorted.len(),
        "0x1D 不得出現重複序號"
    );

    let max_del_idx = pkts
        .iter()
        .rposition(|p| matches!(p, UoPacket::DeleteObject { .. }))
        .expect("應下發 0x1D");
    let content_idx = pkts
        .iter()
        .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
        .expect("應下發 0x3C");
    let buy_idx = pkts
        .iter()
        .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
        .expect("應下發 0x74");
    let display_idx = pkts
        .iter()
        .position(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        })
        .expect("應下發 0x24");

    assert!(
        max_del_idx < content_idx && content_idx < buy_idx && buy_idx < display_idx,
        "0x1D 必須嚴格早於 0x3C -> 0x74 -> 0x24"
    );
    assert_eq!(display_idx, pkts.len() - 1, "0x24 必須置於最後");
    assert_eq!(
        pkts.iter()
            .filter(|p| matches!(p, UoPacket::ContainerOpen { .. }))
            .count(),
        1,
        "不得重複下發 0x24（no double gump）"
    );
    match &pkts[buy_idx] {
        UoPacket::OpenBuyWindow {
            container_serial,
            items,
        } => {
            assert_eq!(*container_serial, links.shop_buy_serial);
            assert_eq!(
                items.iter().map(|e| e.price).collect::<Vec<_>>(),
                vec![21, 55, 123]
            );
        }
        _ => unreachable!(),
    }
}

#[test]
fn test_cardh_no_sync_state_emits_0x1d_for_ecs_0x1b_children_and_keeps_0x1a_sync() {
    use ardor_uo::core::ecs::components::VendorShopSyncState;

    let (mut world, sender) = setup_world();
    let (sid, player, _bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xFB, 1495, 1628);
    drain_events(&mut rx);

    let (vendor, vendor_serial, links, restock_serials) = spawn_cardh_sample_vendor(&mut world);
    assert!(
        world.get::<VendorShopSyncState>(player).is_none(),
        "登入無 AOI 進入前不應存在 VendorShopSyncState"
    );

    // 1. 無 VendorShopSyncState 直接雙擊購買：仍須對 ECS 0x1B 子商品下發 0x1D，並首次同步 0x1A 0x25
    handle_use_item(&mut world, sid, 0xFB, vendor_serial | 0x8000_0000);
    let pkts = collect_send_packets(&mut rx);
    assert_buy_window_packets_and_0x1d_order(&pkts, vendor_serial, &links, &restock_serials);
    assert_eq!(
        pkts.iter()
            .filter(|p| matches!(
                p,
                UoPacket::AddToContainer(info) if info.container == links.shop_buy_serial
            ))
            .count(),
        3,
        "首次同步 0x1A 仍必須發送 3 筆 0x25"
    );

    // 即使客戶端先前已殘留 0x1B 容器與這 3 筆子商品，無 VendorShopSyncState 的伺服器封包亦能清空 0x1B 並開出 3 欄
    let mut stale_client = SimulatedClientBuyState::default();
    stale_client.apply(&UoPacket::EquipUpdate {
        item_serial: links.shop_buy_restock_serial,
        item_id: ITEM_ID_VENDOR_SHOP_CONTAINER,
        layer: layer::SHOP_BUY_RESTOCK,
        parent_serial: vendor_serial,
        hue: 0,
    });
    for &r_serial in &restock_serials {
        stale_client.apply(&UoPacket::AddToContainer(
            ardor_uo::network::codec::ContainerItemInfo {
                serial: r_serial,
                item_id: 7028,
                amount: 10,
                x: 1,
                y: 20,
                container: links.shop_buy_restock_serial,
                hue: 0,
            },
        ));
    }
    let mut fresh_client = SimulatedClientBuyState::default();
    for pkt in &pkts {
        stale_client.apply(pkt);
        fresh_client.apply(pkt);
    }
    for client in [&stale_client, &fresh_client] {
        assert_eq!(
            client
                .container_items
                .get(&links.shop_buy_restock_serial)
                .map(Vec::len),
            Some(0),
            "0x1B 必須為空"
        );
        assert_eq!(
            client.gump_opens,
            vec![Ok(vec![(7028, 123), (5049, 55), (3921, 21)])],
            "應僅產出 3 欄正確價格且無 NRE"
        );
    }

    // 2. 移除 VendorShopSyncState 後改用語音 buy：同樣發射 0x1D、補齊 0x1A 0x25 且 0x1B 保持空
    world.entity_mut(player).remove::<VendorShopSyncState>();
    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: sid,
            speaker_serial: 0xFB,
            speech_type: 0,
            hue: 0x34,
            font: 3,
            language: String::new(),
            text: "buy".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("發送 voice buy 失敗");
    process_network_commands_in_world(&mut world);
    let voice_pkts = collect_send_packets(&mut rx);
    assert_buy_window_packets_and_0x1d_order(&voice_pkts, vendor_serial, &links, &restock_serials);
    assert_eq!(
        voice_pkts
            .iter()
            .filter(|p| matches!(
                p,
                UoPacket::AddToContainer(info) if info.container == links.shop_buy_serial
            ))
            .count(),
        3
    );
    let _ = vendor;
}

#[test]
fn test_cardh_consecutive_buys_emit_idempotent_0x1d_and_keep_0x1b_empty() {
    use ardor_uo::core::item_network::sync_vendor_shop_containers_to_player;

    let (mut world, sender) = setup_world();
    let (sid, player, _bp, mut rx) =
        spawn_player_with_backpack(&mut world, &sender, 0xFC, 1495, 1628);
    drain_events(&mut rx);

    let (vendor, vendor_serial, links, restock_serials) = spawn_cardh_sample_vendor(&mut world);

    // 先以 FullLayers 完整同步（模擬 AOI 進入，使客戶端 0x1B 持有 3 筆子商品）
    let pre_sync = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
        .expect("FullLayers 同步應成功");
    assert_eq!(pre_sync.item_packets_sent, 6);
    let pre_pkts = collect_send_packets(&mut rx);
    let mut client = SimulatedClientBuyState::default();
    for pkt in &pre_pkts {
        client.apply(pkt);
    }
    assert_eq!(
        client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(3)
    );

    // 第一次購買（雙擊）：發出 0x1D 清空 0x1B
    handle_use_item(&mut world, sid, 0xFC, vendor_serial | 0x8000_0000);
    let first_pkts = collect_send_packets(&mut rx);
    assert_buy_window_packets_and_0x1d_order(&first_pkts, vendor_serial, &links, &restock_serials);
    let first_deletes = collect_deleted_serials_sorted(&first_pkts);
    for pkt in &first_pkts {
        client.apply(pkt);
    }
    assert_eq!(
        client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(0),
        "第一次購買後 0x1B 必須為空"
    );

    // 第二次購買（連續語音 buy）：VendorShopSyncState.restock_items 已空，仍須發出等冪 0x1D 集合且 0x1B 維持空
    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: sid,
            speaker_serial: 0xFC,
            speech_type: 0,
            hue: 0x34,
            font: 3,
            language: String::new(),
            text: "buy".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("發送 voice buy 失敗");
    process_network_commands_in_world(&mut world);
    let second_pkts = collect_send_packets(&mut rx);
    assert_buy_window_packets_and_0x1d_order(&second_pkts, vendor_serial, &links, &restock_serials);
    let second_deletes = collect_deleted_serials_sorted(&second_pkts);
    assert_eq!(
        second_deletes, first_deletes,
        "連續購買發出的 0x1D 序號集合必須相等（冪等）"
    );
    for pkt in &second_pkts {
        client.apply(pkt);
    }
    assert_eq!(
        client
            .container_items
            .get(&links.shop_buy_restock_serial)
            .map(Vec::len),
        Some(0),
        "第二次購買後 0x1B 亦必須維持空"
    );
    assert_eq!(
        client.gump_opens,
        vec![
            Ok(vec![(7028, 123), (5049, 55), (3921, 21)]),
            Ok(vec![(7028, 123), (5049, 55), (3921, 21)]),
        ],
        "連續購買兩次皆應只產出 3 欄正確價格且無 NRE"
    );
}
