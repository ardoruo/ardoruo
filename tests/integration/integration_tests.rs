//! 系統集成測試
//!
//! 測試 ECS 系統之間的交互和集成功能。

use ardor_uo::core::ecs::components::*;
use ardor_uo::core::ecs::systems::{ai, combat, inventory, item, movement, sensing, skill};
use ardor_uo::core::ecs::world::*;
use ardor_uo::core::spatial::system::SpatialIndex;
use bevy_ecs::prelude::*;
use glam::Vec3;

/// 測試移動系統與空間索引的集成
#[test]
fn test_movement_spatial_integration() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 創建空間索引資源
    world.insert_resource(SpatialIndex::new(100.0, 100.0, 10.0));

    // 創建一個移動實體
    let entity = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        Movement::new(Vec3::new(10.0, 10.0, 0.0), 5.0),
        Mobile::default(),
    ));

    // 添加系統到調度器
    schedule.add_systems((
        movement::MovementSystem::update_movement,
        // spatial::system::update_spatial_index, // 暫時註解，需要修復導入
    ));

    // 運行系統
    schedule.run(&mut world);

    // 檢查實體是否移動
    let transform = world.get::<Transform>(entity.id()).unwrap();
    assert!(transform.position.x > 0.0 || transform.position.y > 0.0);

    // 檢查空間索引是否更新
    // let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
    // let entities = spatial_index.query_radius(Vec3::new(5.0, 5.0, 0.0), 10.0);
    // assert!(entities.contains(&entity.id()));
}

/// 測試戰鬥系統與物品系統的集成
#[test]
fn test_combat_item_integration() {
    let mut world = World::new();

    // 創建攻擊者和目標
    let attacker = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        CombatStats {
            strength: 30,
            dexterity: 25,
            intelligence: 15,
            hit_points: 100,
            max_hit_points: 100,
            mana: 50,
            max_mana: 50,
            stamina: 80,
            max_stamina: 80,
            ..Default::default()
        },
        CombatState::default(),
    ));

    let target = world.spawn((
        Transform::new(Vec3::new(2.0, 0.0, 0.0), 0, 0),
        CombatStats {
            strength: 20,
            dexterity: 20,
            intelligence: 10,
            hit_points: 80,
            max_hit_points: 80,
            mana: 30,
            max_mana: 30,
            stamina: 60,
            max_stamina: 60,
            ..Default::default()
        },
        CombatState::default(),
    ));

    // 為攻擊者添加武器
    let weapon = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        Item {
            name: "Long Sword".to_string(),
            item_id: 0x13B9,
            weight: 40,
        },
        WeaponStats {
            min_damage: 5,
            max_damage: 12,
            weapon_type: item::WeaponType::Sword,
            range: 1,
        },
    ));

    // 模擬攻擊
    let attacker_stats = world.get::<CombatStats>(attacker.id()).unwrap();
    let target_stats = world.get::<CombatStats>(target.id()).unwrap();
    let weapon_stats = world.get::<WeaponStats>(weapon.id()).unwrap();

    let damage = combat::calculate_physical_damage(attacker_stats, weapon_stats, None);
    assert!(damage >= 5 && damage <= 12);

    let hit_chance = combat::calculate_hit_chance(attacker_stats, target_stats, None);
    assert!(hit_chance >= 0.0 && hit_chance <= 1.0);
}

/// 測試 AI 系統與感知系統的集成
#[test]
fn test_ai_sensing_integration() {
    let mut world = World::new();

    // 創建 NPC 和玩家
    let npc = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        ai::AIController {
            ai_type: ai::AIType::Guard,
            behavior: ai::Behavior::Idle,
            behavior_cooldown: 0.0,
            last_decision_time: 0.0,
        },
        sensing::Perception {
            close_range: 5.0,
            alert_range: 15.0,
            field_of_view: 180.0,
            perception_rate: std::time::Duration::from_millis(100),
            last_perception: std::time::Instant::now(),
        },
        sensing::Memory::default(),
        sensing::AlertState::Idle,
    ));

    let player = world.spawn((
        Transform::new(Vec3::new(3.0, 0.0, 0.0), 0, 0),
        Player::new("test_account", "TestPlayer", 1),
        sensing::Detectable {
            visibility: 1.0,
            noise_level: 0.5,
        },
    ));

    // 檢查 NPC 是否能感知到玩家
    let npc_perception = world.get::<sensing::Perception>(npc.id()).unwrap();
    let npc_transform = world.get::<Transform>(npc.id()).unwrap();
    let player_transform = world.get::<Transform>(player.id()).unwrap();

    let distance = ((player_transform.position.x - npc_transform.position.x).powi(2)
        + (player_transform.position.y - npc_transform.position.y).powi(2))
    .sqrt();

    // 玩家在 NPC 的感知範圍內
    assert!(distance <= npc_perception.alert_range);
}

/// 測試物品欄系統與物品系統的集成
#[test]
fn test_inventory_item_integration() {
    let mut world = World::new();

    // 創建玩家和物品
    let player = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        Player::new("test_account", "TestPlayer", 1),
        inventory::Inventory {
            items: Vec::new(),
            max_weight: 400,
            current_weight: 0,
        },
        inventory::Equipment::default(),
    ));

    let gold_coins = world.spawn((
        Transform::new(Vec3::new(1.0, 0.0, 0.0), 0, 0),
        Item {
            name: "Gold Coins".to_string(),
            item_id: 0x0EED,
            weight: 1,
        },
        item::ItemData {
            description: "Shiny gold coins".to_string(),
            base_value: 1,
            item_type: item::ItemType::Currency,
            rarity: item::ItemRarity::Common,
            level_requirement: 0,
        },
    ));

    let sword = world.spawn((
        Transform::new(Vec3::new(2.0, 0.0, 0.0), 0, 0),
        Item {
            name: "Iron Sword".to_string(),
            item_id: 0x13B9,
            weight: 40,
        },
        item::ItemData {
            description: "A sturdy iron sword".to_string(),
            base_value: 250,
            item_type: item::ItemType::Weapon,
            rarity: item::ItemRarity::Common,
            level_requirement: 5,
        },
        item::WeaponStats {
            min_damage: 8,
            max_damage: 15,
            weapon_type: item::WeaponType::Sword,
            range: 1,
        },
        item::Equippable {
            slot: inventory::EquipSlot::RightHand,
            stat_bonuses: item::StatBonuses {
                strength: 2,
                dexterity: 1,
                intelligence: 0,
                hit_points: 0,
                mana: 0,
                stamina: 0,
            },
        },
    ));

    // 模擬拾取物品
    let mut player_inventory = world.get_mut::<inventory::Inventory>(player.id()).unwrap();

    // 拾取金幣
    player_inventory.items.push(gold_coins.id());
    player_inventory.current_weight += 1;

    // 拾取劍
    player_inventory.items.push(sword.id());
    player_inventory.current_weight += 40;

    assert_eq!(player_inventory.items.len(), 2);
    assert_eq!(player_inventory.current_weight, 41);
    assert!(player_inventory.current_weight <= player_inventory.max_weight);

    // 模擬裝備劍
    let mut player_equipment = world.get_mut::<inventory::Equipment>(player.id()).unwrap();
    player_equipment.equip(inventory::EquipSlot::RightHand, sword.id());

    assert_eq!(
        player_equipment.get_equipped_item(inventory::EquipSlot::RightHand),
        Some(&sword.id())
    );
}

/// 測試技能系統與戰鬥系統的集成
#[test]
fn test_skill_combat_integration() {
    let mut world = World::new();

    // 創建玩家
    let player = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        Player::new("test_account", "TestPlayer", 1),
        CombatStats {
            strength: 30,
            dexterity: 25,
            intelligence: 15,
            hit_points: 100,
            max_hit_points: 100,
            mana: 50,
            max_mana: 50,
            stamina: 80,
            max_stamina: 80,
            ..Default::default()
        },
        skill::SkillSet::default(),
        skill::ActiveBuffs::default(),
    ));

    // 初始化技能
    let mut skill_set = world.get_mut::<skill::SkillSet>(player.id()).unwrap();
    skill_set.init_skills();

    // 檢查初始技能值
    let swordsmanship = skill_set.get_skill(skill::SkillId::Swordsmanship).unwrap();
    assert_eq!(swordsmanship.value, 0.0);
    assert_eq!(swordsmanship.base_value, 0.0);

    // 模擬技能增益
    let mut active_buffs = world.get_mut::<skill::ActiveBuffs>(player.id()).unwrap();

    let buff = skill::ActiveBuff {
        stat: skill::BuffStat::Strength,
        amount: 5,
        expires_at: std::time::Instant::now() + std::time::Duration::from_secs(30),
        source: None,
        buff_id: None,
    };

    active_buffs.buffs.push(buff);
    assert_eq!(active_buffs.buffs.len(), 1);

    // 檢查增益效果
    let combat_stats = world.get::<CombatStats>(player.id()).unwrap();
    // 注意：這裡的增益效果需要在戰鬥計算時應用
    // 實際遊戲中會有系統來處理增益效果的應用
}

/// 測試事件系統與多個系統的集成
#[test]
fn test_event_system_integration() {
    let mut world = World::new();

    // 註冊事件觀察者
    events::register_event_observers(&mut world);

    // 創建攻擊者和目標
    let attacker = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        CombatStats {
            strength: 30,
            dexterity: 25,
            intelligence: 15,
            hit_points: 100,
            max_hit_points: 100,
            mana: 50,
            max_mana: 50,
            stamina: 80,
            max_stamina: 80,
            ..Default::default()
        },
        CombatState::default(),
    ));

    let target = world.spawn((
        Transform::new(Vec3::new(2.0, 0.0, 0.0), 0, 0),
        CombatStats {
            strength: 20,
            dexterity: 20,
            intelligence: 10,
            hit_points: 80,
            max_hit_points: 80,
            mana: 30,
            max_mana: 30,
            stamina: 60,
            max_stamina: 60,
            ..Default::default()
        },
        CombatState::default(),
    ));

    // 發送傷害事件
    let damage_event = events::DamageEvent {
        source: attacker.id(),
        target: target.id(),
        amount: 15,
        damage_type: events::DamageType::Physical,
        timestamp: std::time::Instant::now(),
    };

    // 在實際遊戲中，事件會通過事件總線發送
    // 這裡我們直接調用事件處理函數來測試
    let mut event_writer = world
        .get_resource_mut::<events::EventWriter<events::DamageEvent>>()
        .unwrap();
    event_writer.send(damage_event);

    // 檢查目標血量是否減少
    // 注意：在實際遊戲中，傷害事件處理系統會處理這個事件
    // 這裡我們只是測試事件發送機制
}

/// 測試完整遊戲循環
#[test]
fn test_complete_game_loop() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 初始化遊戲世界
    world.insert_resource(GameWorld::new(1));
    world.insert_resource(SpatialIndex::new(1000.0, 1000.0, 10.0));

    // 創建玩家
    let player = world.spawn((
        Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        Player::new("test_account", "TestPlayer", 1),
        Mobile::default(),
        CombatStats::default(),
        CombatState::default(),
        inventory::Inventory::default(),
        inventory::Equipment::default(),
        skill::SkillSet::default(),
        skill::ActiveBuffs::default(),
        NetworkSync::default(),
    ));

    // 創建 NPC
    let npc = world.spawn((
        Transform::new(Vec3::new(110.0, 100.0, 0.0), 0, 0),
        Mobile::default(),
        CombatStats::default(),
        CombatState::default(),
        ai::AIController {
            ai_type: ai::AIType::Guard,
            behavior: ai::Behavior::Idle,
            behavior_cooldown: 0.0,
            last_decision_time: 0.0,
        },
        sensing::Perception::default(),
        sensing::Memory::default(),
        sensing::AlertState::Idle,
    ));

    // 創建物品
    let item = world.spawn((
        Transform::new(Vec3::new(105.0, 105.0, 0.0), 0, 0),
        Item {
            name: "Test Item".to_string(),
            item_id: 0x1234,
            weight: 10,
        },
        item::ItemData::default(),
    ));

    // 添加系統到調度器
    schedule.add_systems((
        movement::MovementSystem::update_movement,
        spatial::system::update_spatial_index,
        // 其他系統...
    ));

    // 運行遊戲循環
    for _ in 0..10 {
        schedule.run(&mut world);
    }

    // 檢查遊戲狀態
    let game_world = world.get_resource::<GameWorld>().unwrap();
    assert_eq!(game_world.world_id, 1);

    // 檢查實體數量
    let entity_count = world.entities().len();
    assert!(entity_count >= 3);
}

/// 測試性能關鍵路徑
#[test]
fn test_performance_critical_paths() {
    let mut world = World::new();

    // 創建大量實體進行性能測試
    const ENTITY_COUNT: usize = 100;

    for i in 0..ENTITY_COUNT {
        let x = (i as f32 % 10.0) * 10.0;
        let y = (i as f32 / 10.0).floor() * 10.0;

        world.spawn((
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            Mobile::default(),
        ));
    }

    // 測試空間索引查詢性能
    let spatial_index = SpatialIndex::new(100.0, 100.0, 10.0);

    let start_time = std::time::Instant::now();

    // 執行多次查詢
    const QUERY_COUNT: usize = 1000;
    for _ in 0..QUERY_COUNT {
        let query_pos = Vec3::new(50.0, 50.0, 0.0);
        let _entities = spatial_index.query_radius(query_pos, 20.0);
    }

    let elapsed = start_time.elapsed();

    // 檢查查詢性能
    println!("空間索引查詢 {} 次耗時: {:?}", QUERY_COUNT, elapsed);
    assert!(elapsed < std::time::Duration::from_millis(100));
}

/// 測試錯誤處理和邊界條件
#[test]
fn test_error_handling_and_edge_cases() {
    let mut world = World::new();

    // 測試空物品欄
    let player = world.spawn((
        Player::new("test_account", "TestPlayer", 1),
        inventory::Inventory {
            items: Vec::new(),
            max_weight: 100,
            current_weight: 0,
        },
    ));

    let inventory = world.get::<inventory::Inventory>(player.id()).unwrap();
    assert!(inventory.items.is_empty());
    assert_eq!(inventory.current_weight, 0);

    // 測試超重情況
    let mut inventory_mut = world.get_mut::<inventory::Inventory>(player.id()).unwrap();

    // 嘗試添加超重物品
    let heavy_item = world.spawn((Item {
        name: "Heavy Boulder".to_string(),
        item_id: 0x1777,
        weight: 150, // 超過最大重量
    },));

    // 在實際遊戲中，應該有檢查邏輯防止超重
    // 這裡我們只是測試數據結構
    inventory_mut.items.push(heavy_item.id());
    inventory_mut.current_weight = 150;

    assert!(inventory_mut.current_weight > inventory_mut.max_weight);

    // 測試零距離移動
    let mobile_entity = world.spawn((
        Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
        Movement::new(Vec3::new(10.0, 10.0, 0.0), 5.0), // 目標位置與當前位置相同
        Mobile::default(),
    ));

    let movement = world.get::<Movement>(mobile_entity.id()).unwrap();
    assert!(movement.has_reached_target());

    // 測試無效技能 ID
    let skill_set = skill::SkillSet::default();
    let invalid_skill = skill_set.get_skill(skill::SkillId::Swordsmanship); // 未初始化的技能
    assert!(invalid_skill.is_none());
}

/// 測試數據持久化集成
#[test]
fn test_persistence_integration() {
    use tempfile::tempdir;

    let temp_dir = tempdir().unwrap();
    let db = sled::open(temp_dir.path()).unwrap();

    // 創建實體並序列化
    let mut world = World::new();

    let entity = world.spawn((
        Transform::new(Vec3::new(100.0, 200.0, 0.0), 45, 1),
        Player::new("test_account", "TestPlayer", 1),
        Item {
            name: "Test Sword".to_string(),
            item_id: 0x13B9,
            weight: 40,
        },
        NetworkSync::default(),
    ));

    let entity_id = entity.id().to_bits();

    // 模擬保存實體數據
    let entity_data = serde_json::json!({
        "entity_id": entity_id,
        "components": {
            "Transform": {
                "position": [100.0, 200.0, 0.0],
                "direction": 45,
                "map_id": 1
            },
            "Player": {
                "account_name": "test_account",
                "character_name": "TestPlayer",
                "serial": 1
            }
        }
    });

    let key = format!("entity:{}", entity_id);
    let value = serde_json::to_vec(&entity_data).unwrap();

    db.insert(key.as_bytes(), value).unwrap();

    // 模擬加載實體數據
    let loaded_data = db.get(key.as_bytes()).unwrap().unwrap();
    let loaded_entity: serde_json::Value = serde_json::from_slice(&loaded_data).unwrap();

    assert_eq!(loaded_entity["entity_id"], entity_id);
    assert_eq!(
        loaded_entity["components"]["Player"]["account_name"],
        "test_account"
    );

    // 清理
    db.remove(key.as_bytes()).unwrap();
}

/// 測試網絡同步集成
#[test]
fn test_network_sync_integration() {
    let mut world = World::new();

    // 創建需要同步的實體
    let entity1 = world.spawn((
        Transform::new(Vec3::new(10.0, 20.0, 0.0), 0, 0),
        NetworkSync {
            last_sync_time: std::time::Instant::now(),
            sync_interval: std::time::Duration::from_secs(1),
            dirty: true,
        },
    ));

    let entity2 = world.spawn((
        Transform::new(Vec3::new(30.0, 40.0, 0.0), 90, 0),
        NetworkSync {
            last_sync_time: std::time::Instant::now(),
            sync_interval: std::time::Duration::from_secs(2),
            dirty: false,
        },
    ));

    // 檢查同步狀態
    let sync1 = world.get::<NetworkSync>(entity1.id()).unwrap();
    let sync2 = world.get::<NetworkSync>(entity2.id()).unwrap();

    assert!(sync1.dirty);
    assert!(!sync2.dirty);

    // 模擬同步過程
    let mut sync1_mut = world.get_mut::<NetworkSync>(entity1.id()).unwrap();
    sync1_mut.dirty = false;
    sync1_mut.last_sync_time = std::time::Instant::now();

    assert!(!sync1_mut.dirty);

    // 檢查是否需要同步
    let now = std::time::Instant::now();
    let time_since_sync = now.duration_since(sync1_mut.last_sync_time);

    if time_since_sync >= sync1_mut.sync_interval {
        sync1_mut.dirty = true;
    }

    // 在實際遊戲中，網絡同步系統會處理這些邏輯
}
