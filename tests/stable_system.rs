use ardor_uo::core::ecs::components::{
    Item, Mobile, Player, SummonComponent, Tag, Tamable, Transform,
};
use ardor_uo::core::ecs::systems::combat::{CombatState, CombatStats};
use ardor_uo::core::ecs::systems::followers;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::npc::{
    DefaultNpcRouter, FunctionalNpcRole, NpcDispatchAction, NpcInteractionRequest,
    NpcInteractionTrigger, StableInteractMode, dispatch_npc_interaction, spawn_functional_npc,
};
use ardor_uo::core::ecs::systems::stable::{
    StableConfig, StableError, StableService, StableSpeechCommand,
    handle_stable_speech_command_in_world, list_stabled_pets, parse_stable_speech_command,
    stable_claim_all, stable_claim_pet, stable_deposit_pet,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ITEM_ID_GOLD, ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, UoAppearance};
use ardor_uo::core::target_cursor::{
    RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};
use bevy_ecs::prelude::*;
use glam::Vec3;
use tempfile::tempdir;
use tokio::sync::mpsc;

fn setup_base_world() -> World {
    let mut world = World::new();
    world.insert_resource(EntityMappingManager::new());
    world.insert_resource(StableConfig {
        deposit_fee_gold: 0,
        ..StableConfig::default()
    });
    world
}

fn spawn_player(world: &mut World, name: &str, pos: Vec3) -> (Entity, u32) {
    let player_entity = world
        .spawn((
            Player {
                character_name: name.to_string(),
                hit_points: 100,
                max_hit_points: 100,
                followers: 0,
                followers_max: 5,
                ..Player::default()
            },
            Transform::new(pos, 0, 0),
            Mobile::default(),
        ))
        .id();
    let serial = {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        mapping.register_entity(player_entity)
    };
    world.get_mut::<Player>(player_entity).unwrap().player_id = serial;
    (player_entity, serial)
}

fn spawn_tamed_pet(
    world: &mut World,
    owner_serial: u32,
    name: &str,
    pos: Vec3,
    control_slots: u8,
    body_type: u16,
    hue: u16,
) -> (Entity, u32) {
    let pet_entity = world
        .spawn((
            Transform::new(pos, 0, 0),
            Mobile::default(),
            UoAppearance {
                body_type,
                hue,
                status_flags: 0,
                notoriety: 1,
            },
            CombatStats {
                strength: 120,
                dexterity: 90,
                intelligence: 45,
                hit_points: 150,
                max_hit_points: 180,
                mana: 20,
                max_mana: 20,
                stamina: 80,
                max_stamina: 90,
                ..CombatStats::default()
            },
            CombatState::default(),
            Tamable::new(55.5, control_slots),
            Tag(name.to_string()),
        ))
        .id();
    let pet_serial = {
        let mut mapping = world.resource_mut::<EntityMappingManager>();
        mapping.register_entity(pet_entity)
    };
    followers::try_register_follower(world, pet_entity, owner_serial, control_slots, None, true)
        .expect("測試中註冊馴服寵物應成功");
    (pet_entity, pet_serial)
}

fn attach_backpack_with_gold(world: &mut World, player: Entity, amount: u16) -> Entity {
    let backpack = world
        .spawn((
            Container {
                items: Vec::new(),
                max_items: u16::MAX,
                max_weight: u16::MAX,
                current_weight: 0,
                is_locked: false,
            },
            ItemLocation::Ground,
        ))
        .id();
    world.entity_mut(player).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        backpack_serial: 0,
        layers: Vec::new(),
    });
    if amount > 0 {
        let gold = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount,
                    weight: 1,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(backpack)
            .unwrap()
            .items
            .push(gold);
    }
    backpack
}

#[test]
fn test_stable_deposit_persists_despawns_and_reloads_across_sqlite_reopen() {
    let dir = tempdir().expect("建立暫存目錄失敗");
    let storage_cfg = StorageConfig::new(dir.path().join("stable_test.db"));

    let (player_serial, deposited_pet_id) = {
        let storage = PersistenceStorage::open(&storage_cfg).expect("開啟儲存失敗");
        let mut world = setup_base_world();
        world.insert_resource(StableService::new(storage.stable_store()));

        let (player, player_serial) =
            spawn_player(&mut world, "Tamer", Vec3::new(100.0, 100.0, 0.0));
        let stablemaster = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Stablemaster,
            "Barnaby",
            Transform::new(Vec3::new(103.0, 100.0, 0.0), 0, 0),
        );
        let (pet, pet_serial) = spawn_tamed_pet(
            &mut world,
            player_serial,
            "Shadowmane",
            Vec3::new(101.0, 101.0, 0.0),
            2,
            0x00C8,
            0x0455,
        );
        assert_eq!(world.get::<Player>(player).unwrap().followers(), 2);

        let deposit = stable_deposit_pet(&mut world, player, Some(stablemaster), pet)
            .expect("寄放名下寵物應成功");
        assert_eq!(deposit.pet_name, "Shadowmane");
        assert_eq!(deposit.stabled_count, 1);

        // 寄放後寵物應暫時移出世界、解除序列號註冊，並歸還跟隨者槽位
        assert!(world.get_entity(pet).is_err());
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(pet_serial)
                .is_none()
        );
        assert_eq!(world.get::<Player>(player).unwrap().followers(), 0);

        storage.flush_sync().expect("刷盤失敗");
        (player_serial, deposit.pet_id)
    };

    // 模擬伺服器重啟：重開 PersistenceStorage 並建構全新 World，驗證可持久化重載並領回
    let reopened = PersistenceStorage::open(&storage_cfg).expect("重開儲存失敗");
    let mut new_world = setup_base_world();
    new_world.insert_resource(StableService::new(reopened.stable_store()));

    let (player, _) = spawn_player(&mut new_world, "Tamer", Vec3::new(200.0, 200.0, 0.0));
    // 重建世界後保持同一玩家序列號以驗證跨重啟歸屬
    new_world
        .resource_mut::<EntityMappingManager>()
        .unregister_entity(player);
    new_world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(player, player_serial);
    new_world.get_mut::<Player>(player).unwrap().player_id = player_serial;

    let stablemaster = spawn_functional_npc(
        &mut new_world,
        FunctionalNpcRole::Stablemaster,
        "Barnaby",
        Transform::new(Vec3::new(202.0, 200.0, 0.0), 0, 0),
    );

    let stabled = list_stabled_pets(&mut new_world, player).expect("重載後查詢獸欄清單應成功");
    assert_eq!(stabled.len(), 1);
    assert_eq!(stabled[0].pet_id, deposited_pet_id);
    assert_eq!(stabled[0].name, "Shadowmane");
    assert_eq!(stabled[0].body_type, 0x00C8);
    assert_eq!(stabled[0].hue, 0x0455);

    let claimed = stable_claim_pet(
        &mut new_world,
        player,
        Some(stablemaster),
        Some("shadowmane"),
    )
    .expect("領回寵物應成功");
    assert_eq!(claimed.pet_name, "Shadowmane");
    assert!(claimed.entity_serial.is_some());

    // 驗證領回後於玩家身邊重新生成、恢復歸屬與數值，且資料庫已清除該筆記錄
    let player_tf = new_world.get::<Transform>(player).unwrap().position;
    let pet_tf = new_world.get::<Transform>(claimed.entity).unwrap().position;
    assert!(player_tf.distance(pet_tf) <= 2.0);

    let summon = new_world.get::<SummonComponent>(claimed.entity).unwrap();
    assert_eq!(summon.owner, player_serial);
    assert_eq!(summon.control_slots, 2);
    assert!(summon.is_tamed);
    assert!(summon.expire_at.is_none());

    let stats = new_world.get::<CombatStats>(claimed.entity).unwrap();
    assert_eq!(stats.hit_points, 150);
    assert_eq!(stats.max_hit_points, 180);
    assert_eq!(stats.strength, 120);

    let appearance = new_world.get::<UoAppearance>(claimed.entity).unwrap();
    assert_eq!(appearance.body_type, 0x00C8);
    assert_eq!(appearance.hue, 0x0455);

    assert_eq!(new_world.get::<Player>(player).unwrap().followers(), 2);
    assert!(
        list_stabled_pets(&mut new_world, player)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn test_stable_rejects_when_full() {
    let mut world = setup_base_world();
    world.insert_resource(StableConfig {
        base_slots: 1,
        max_slots: 1,
        use_skill_bonus: false,
        deposit_fee_gold: 0,
        ..StableConfig::default()
    });

    let (player, player_serial) = spawn_player(&mut world, "Tamer", Vec3::new(50.0, 50.0, 0.0));
    let npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "Stablemaster",
        Transform::new(Vec3::new(51.0, 50.0, 0.0), 0, 0),
    );
    let (pet1, _) = spawn_tamed_pet(
        &mut world,
        player_serial,
        "Horse1",
        Vec3::new(50.0, 51.0, 0.0),
        1,
        0x00C8,
        0,
    );
    let (pet2, _) = spawn_tamed_pet(
        &mut world,
        player_serial,
        "Horse2",
        Vec3::new(50.0, 52.0, 0.0),
        1,
        0x00C8,
        0,
    );

    stable_deposit_pet(&mut world, player, Some(npc), pet1).expect("第一隻寵物應成功寄放");
    let err = stable_deposit_pet(&mut world, player, Some(npc), pet2)
        .expect_err("超過獸欄上限時應拒絕寄放");
    assert_eq!(err, StableError::StableFull { current: 1, max: 1 });
    assert!(
        world.get_entity(pet2).is_ok(),
        "被拒絕寄放的寵物應留在世界中"
    );
}

#[test]
fn test_stable_rejects_non_owner_untamed_and_out_of_range() {
    let mut world = setup_base_world();
    let (owner, owner_serial) = spawn_player(&mut world, "Owner", Vec3::new(10.0, 10.0, 0.0));
    let (other, other_serial) = spawn_player(&mut world, "Thief", Vec3::new(11.0, 10.0, 0.0));
    let npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "Stablemaster",
        Transform::new(Vec3::new(12.0, 10.0, 0.0), 0, 0),
    );

    let (owners_pet, _) = spawn_tamed_pet(
        &mut world,
        owner_serial,
        "Llama",
        Vec3::new(10.0, 11.0, 0.0),
        1,
        0x00DC,
        0,
    );

    // 非主人不得寄放他人寵物
    let err =
        stable_deposit_pet(&mut world, other, Some(npc), owners_pet).expect_err("非主人應被拒絕");
    assert_eq!(
        err,
        StableError::NotPetOwner {
            expected_owner: other_serial,
            actual_owner: owner_serial,
        }
    );
    assert!(world.get_entity(owners_pet).is_ok());

    // 野生動物不得寄放
    let wild_animal = world
        .spawn((
            Transform::new(Vec3::new(10.0, 12.0, 0.0), 0, 0),
            Mobile::default(),
            Tamable::default(),
        ))
        .id();
    assert_eq!(
        stable_deposit_pet(&mut world, owner, Some(npc), wild_animal).unwrap_err(),
        StableError::NotAPet(wild_animal)
    );

    // 魔法限時召喚物不得寄放
    let summoned = world
        .spawn((
            Transform::new(Vec3::new(10.0, 12.0, 0.0), 0, 0),
            Mobile::default(),
            SummonComponent::new(owner_serial, 1, Some(9_999_999), false),
        ))
        .id();
    assert_eq!(
        stable_deposit_pet(&mut world, owner, Some(npc), summoned).unwrap_err(),
        StableError::NotAPet(summoned)
    );

    // 距離過遠不得寄放
    let far_npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "FarStablemaster",
        Transform::new(Vec3::new(500.0, 500.0, 0.0), 0, 0),
    );
    assert!(matches!(
        stable_deposit_pet(&mut world, owner, Some(far_npc), owners_pet),
        Err(StableError::OutOfRange { .. })
    ));
}

#[test]
fn test_stable_claim_rejects_when_follower_slots_full_without_losing_pet() {
    let mut world = setup_base_world();
    let (player, player_serial) = spawn_player(&mut world, "Tamer", Vec3::new(30.0, 30.0, 0.0));
    let npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "Stablemaster",
        Transform::new(Vec3::new(32.0, 30.0, 0.0), 0, 0),
    );
    let (dragon, _) = spawn_tamed_pet(
        &mut world,
        player_serial,
        "Dragon",
        Vec3::new(31.0, 30.0, 0.0),
        4,
        0x003B,
        0,
    );
    stable_deposit_pet(&mut world, player, Some(npc), dragon).expect("寄放龍應成功");

    // 佔用掉 2 格跟隨者槽位，剩下 3 格不足以領回 4 格的龍
    world
        .get_mut::<Player>(player)
        .unwrap()
        .acquire_follower_slots(2);

    let err = stable_claim_pet(&mut world, player, Some(npc), None)
        .expect_err("跟隨者槽位不足時應拒絕領回");
    assert_eq!(err, StableError::FollowerSlotsFull { used: 2, max: 5 });
    assert_eq!(
        list_stabled_pets(&mut world, player).unwrap().len(),
        1,
        "拒絕領回時不得遺失獸欄中的寵物記錄"
    );

    // 釋放槽位後即可順利領回
    world
        .get_mut::<Player>(player)
        .unwrap()
        .release_follower_slots(2);
    let claimed =
        stable_claim_pet(&mut world, player, Some(npc), None).expect("釋放槽位後應可領回");
    assert_eq!(claimed.pet_name, "Dragon");
}

#[test]
fn test_stable_deposit_deducts_gold_and_rejects_insufficient_funds() {
    let mut world = setup_base_world();
    world.insert_resource(StableConfig {
        deposit_fee_gold: 30,
        ..StableConfig::default()
    });

    let (player, player_serial) = spawn_player(&mut world, "Tamer", Vec3::new(40.0, 40.0, 0.0));
    attach_backpack_with_gold(&mut world, player, 10);
    let npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "Stablemaster",
        Transform::new(Vec3::new(41.0, 40.0, 0.0), 0, 0),
    );
    let (pet, _) = spawn_tamed_pet(
        &mut world,
        player_serial,
        "Ostard",
        Vec3::new(40.0, 41.0, 0.0),
        1,
        0x00DA,
        0,
    );

    let err =
        stable_deposit_pet(&mut world, player, Some(npc), pet).expect_err("金幣不足時應拒絕寄放");
    assert_eq!(err, StableError::InsufficientGold { required: 30 });
    assert!(world.get_entity(pet).is_ok());

    // 補足背包金幣後應成功寄放並扣款 30 金幣
    let backpack = attach_backpack_with_gold(&mut world, player, 50);
    let res = stable_deposit_pet(&mut world, player, Some(npc), pet).expect("金幣足夠時應寄放成功");
    assert_eq!(res.fee_paid, 30);
    assert!(world.get_entity(pet).is_err());

    let remaining_gold: u32 = world
        .get::<Container>(backpack)
        .unwrap()
        .items
        .iter()
        .filter_map(|&item_ent| world.get::<Item>(item_ent))
        .filter(|item| item.item_id == ITEM_ID_GOLD)
        .map(|item| u32::from(item.amount))
        .sum();
    assert_eq!(remaining_gold, 20);
}

#[test]
fn test_stable_npc_router_and_speech_target_cursor_flow() {
    assert_eq!(
        parse_stable_speech_command("stable"),
        Some(StableSpeechCommand::Deposit)
    );
    assert_eq!(
        parse_stable_speech_command("claim"),
        Some(StableSpeechCommand::Claim(None))
    );
    assert_eq!(
        parse_stable_speech_command("claim Fluffy"),
        Some(StableSpeechCommand::Claim(Some("Fluffy".to_string())))
    );
    assert_eq!(
        parse_stable_speech_command("claimall"),
        Some(StableSpeechCommand::ClaimAll)
    );
    assert_eq!(
        parse_stable_speech_command("stable list"),
        Some(StableSpeechCommand::List)
    );

    let mut world = setup_base_world();
    let (_cmd_tx, cmd_rx) = mpsc::channel(16);
    let mut bridge = EcsNetworkBridge::new(cmd_rx, 64);
    let (tx, mut rx) = mpsc::channel(32);
    let session_id = SessionId(77);
    let (player, player_serial) = spawn_player(&mut world, "Tamer", Vec3::new(70.0, 70.0, 0.0));
    bridge.register_session(session_id, "127.0.0.1:2593".parse().unwrap(), tx);
    bridge.bind_player_entity(
        session_id,
        player,
        "acc".to_string(),
        "Tamer".to_string(),
        player_serial,
        1,
    );
    world.insert_resource(bridge);

    let npc = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Stablemaster,
        "Barnaby",
        Transform::new(Vec3::new(72.0, 70.0, 0.0), 0, 0),
    );
    let (pet, pet_serial) = spawn_tamed_pet(
        &mut world,
        player_serial,
        "Fluffy",
        Vec3::new(71.0, 70.0, 0.0),
        1,
        0x00C8,
        0,
    );

    // 驗證 T-01-12 NpcRoleRouter 整合
    let req = NpcInteractionRequest::new(
        player,
        npc,
        NpcInteractionTrigger::Speech {
            text: "claim Fluffy".to_string(),
        },
    );
    let action = dispatch_npc_interaction(&world, &req, &DefaultNpcRouter).unwrap();
    assert_eq!(
        action,
        NpcDispatchAction::OpenStable {
            player,
            stablemaster: npc,
            mode: StableInteractMode::Claim {
                pet_name: Some("Fluffy".to_string()),
            },
        }
    );

    // 驗證語音 "stable" 下發 0x6C 目標游標並完成寵物寄放
    handle_stable_speech_command_in_world(
        &mut world,
        session_id,
        player,
        player_serial,
        StableSpeechCommand::Deposit,
    );

    let cursor_id = world
        .resource::<TargetCursorRegistry>()
        .active_cursor_for_player(player_serial)
        .expect("應已註冊 0x6C 目標游標");

    let mut saw_target_packet = false;
    while let Ok(evt) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest { .. }) = evt {
            saw_target_packet = true;
        }
    }
    assert!(saw_target_packet, "應下發 0x6C TargetRequest 封包");

    let handled = dispatch_target_response_in_world(
        &mut world,
        session_id,
        player_serial,
        RawTargetResponse {
            cursor_target: 0,
            cursor_id,
            cursor_flags: 0,
            target_serial: pet_serial,
            x: 71,
            y: 70,
            z: 0,
            graphic: 0x00C8,
        },
    );
    assert!(handled);
    assert!(
        world.get_entity(pet).is_err(),
        "目標游標選中後寵物應已寄放並移出世界"
    );

    let claimed_all = stable_claim_all(&mut world, player, Some(npc)).expect("claimall 應成功");
    assert_eq!(claimed_all.len(), 1);
    assert_eq!(claimed_all[0].pet_name, "Fluffy");
}
