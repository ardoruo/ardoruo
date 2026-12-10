//! 基礎集成測試
//!
//! 測試 ECS 系統的基礎功能。

use ardor_uo::core::ecs::components::*;
use ardor_uo::core::ecs::systems::movement;
use bevy_ecs::prelude::*;
use glam::Vec3;

/// 測試移動系統基礎功能
#[test]
fn test_movement_system_basic() {
    let mut world = World::new();

    // 創建一個移動實體
    let entity = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        movement::Movement::new(10, 10, 5.0), // 使用 i32 座標
        Mobile::default(),
    ));

    // 檢查組件是否正確創建
    let transform = world.get::<Transform>(entity.id()).unwrap();
    assert_eq!(transform.position.x, 0.0);
    assert_eq!(transform.position.y, 0.0);

    let movement_comp = world.get::<movement::Movement>(entity.id()).unwrap();
    assert_eq!(movement_comp.target_x, 10);
    assert_eq!(movement_comp.target_y, 10);
    assert_eq!(movement_comp.speed, 5.0);
}

/// 測試移動管理器路徑尋找
#[test]
fn test_movement_manager_pathfinding() {
    use ardor_uo::core::ecs::systems::movement::MovementManager;

    let mut manager = MovementManager::new();

    // 測試直線路徑
    let path = manager.find_path((0, 0, 0), (5, 5, 0));
    assert!(!path.is_empty());

    // 測試添加阻擋點
    manager.add_blocked_tile(2, 2, 0);
    let blocked_path = manager.find_path((0, 0, 0), (5, 5, 0));
    assert!(!blocked_path.is_empty());
}

/// 測試戰鬥系統基礎計算
#[test]
fn test_combat_system_basic() {
    use ardor_uo::core::ecs::systems::combat::{CombatStats, calculate_hit_chance};

    let attacker = CombatStats {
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
    };

    let defender = CombatStats {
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
    };

    let hit_chance = calculate_hit_chance(&attacker, &defender);
    assert!(hit_chance >= 0.0 && hit_chance <= 1.0);
}

/// 測試物品系統基礎功能
#[test]
fn test_item_system_basic() {
    use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};

    let item_data = ItemData {
        item_id: 0x13B9,
        name: "Iron Sword".to_string(),
        description: "A sturdy iron sword".to_string(),
        base_value: 250,
        item_type: ItemType::Weapon,
        rarity: ItemRarity::Common,
        level_requirement: 5,
    };

    assert_eq!(item_data.item_id, 0x13B9);
    assert_eq!(item_data.name, "Iron Sword");
    assert_eq!(item_data.item_type, ItemType::Weapon);
    assert_eq!(item_data.rarity, ItemRarity::Common);
}

/// 測試技能系統基礎功能
#[test]
fn test_skill_system_basic() {
    use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillLockState};

    let skill = Skill {
        id: SkillId::Swordsmanship,
        name: "Swordsmanship".to_string(),
        value: 50.0,
        cap: 100.0,
        lock_state: SkillLockState::Up,
    };

    assert_eq!(skill.id, SkillId::Swordsmanship);
    assert_eq!(skill.value, 50.0);
    assert_eq!(skill.cap, 100.0);
    assert_eq!(skill.lock_state, SkillLockState::Up);
}

/// 測試組件創建和基本操作
#[test]
fn test_component_creation() {
    // 測試 Transform 組件
    let transform = Transform::new(Vec3::new(100.0, 200.0, 0.0), 1, 45);
    assert_eq!(transform.position.x, 100.0);
    assert_eq!(transform.position.y, 200.0);
    assert_eq!(transform.facing, 45);
    assert_eq!(transform.map_id, 1);

    // 測試 Player 組件
    let player = Player::new("test_account", "TestPlayer", 12345);
    assert_eq!(player.account_name, "test_account");
    assert_eq!(player.character_name, "TestPlayer");
    assert_eq!(player.player_id, 12345);

    // 測試 Item 組件
    let item = Item::new(0x13B9, "Iron Sword");
    assert_eq!(item.item_id, 0x13B9);
    assert_eq!(item.name, "Iron Sword");
    assert!(!item.is_broken());

    // 測試 Mobile 組件
    let mobile = Mobile::default();
    assert!(mobile.target_position.is_none());
    assert!(mobile.waypoints.is_empty());
}

/// 測試世界創建和實體管理
#[test]
fn test_world_management() {
    let mut world = World::new();

    // 創建多個實體
    let player_entity = world.spawn((
        Transform::new(Vec3::new(100.0, 200.0, 0.0), 0, 0),
        Player::new("player1", "PlayerOne", 1),
        Mobile::default(),
    ));

    let npc_entity = world.spawn((
        Transform::new(Vec3::new(150.0, 250.0, 0.0), 0, 90),
        Mobile::default(),
    ));

    let item_entity = world.spawn((
        Transform::new(Vec3::new(120.0, 220.0, 0.0), 0, 0),
        Item::new(0x0EED, "Gold Coins"),
    ));

    // 檢查實體數量
    assert_eq!(world.entities().len(), 3);

    // 檢查組件
    let player = world.get::<Player>(player_entity.id()).unwrap();
    assert_eq!(player.character_name, "PlayerOne");

    let npc_transform = world.get::<Transform>(npc_entity.id()).unwrap();
    assert_eq!(npc_transform.facing, 90);

    let item = world.get::<Item>(item_entity.id()).unwrap();
    assert_eq!(item.name, "Gold Coins");

    // 移除實體
    world.despawn(player_entity.id());
    assert_eq!(world.entities().len(), 2);

    // 檢查組件是否被正確移除
    assert!(world.get::<Player>(player_entity.id()).is_none());
}

/// 測試系統集成 - 移動和戰鬥
#[test]
fn test_movement_combat_integration() {
    let mut world = World::new();

    // 創建戰鬥實體
    let combatant = world.spawn((
        Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
        Mobile::default(),
        ardor_uo::core::ecs::systems::combat::CombatStats {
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
        ardor_uo::core::ecs::systems::combat::CombatState::default(),
    ));

    // 檢查組件是否存在
    assert!(world.get::<Transform>(combatant.id()).is_some());
    assert!(world.get::<Mobile>(combatant.id()).is_some());
    assert!(
        world
            .get::<ardor_uo::core::ecs::systems::combat::CombatStats>(combatant.id())
            .is_some()
    );
    assert!(
        world
            .get::<ardor_uo::core::ecs::systems::combat::CombatState>(combatant.id())
            .is_some()
    );

    // 檢查戰鬥狀態
    let combat_stats = world
        .get::<ardor_uo::core::ecs::systems::combat::CombatStats>(combatant.id())
        .unwrap();
    assert_eq!(combat_stats.hit_points, 100);
    assert_eq!(combat_stats.strength, 30);

    // 模擬移動
    let mut transform = world.get_mut::<Transform>(combatant.id()).unwrap();
    transform.position.x = 10.0;
    transform.position.y = 20.0;

    assert_eq!(transform.position.x, 10.0);
    assert_eq!(transform.position.y, 20.0);
}

/// 測試性能關鍵路徑
#[test]
fn test_performance_critical_paths() {
    // 測試大量實體創建
    let mut world = World::new();
    const ENTITY_COUNT: usize = 100;

    for i in 0..ENTITY_COUNT {
        let x = (i as f32 % 10.0) * 10.0;
        let y = (i as f32 / 10.0).floor() * 10.0;

        world.spawn((
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            Mobile::default(),
        ));
    }

    assert_eq!(world.entities().len(), ENTITY_COUNT);

    // 測試查詢性能
    let start_time = std::time::Instant::now();

    let mut mobile_count = 0;
    for (_entity, _transform, _mobile) in world.query::<(&Transform, &Mobile)>().iter(&world) {
        mobile_count += 1;
    }

    let elapsed = start_time.elapsed();

    assert_eq!(mobile_count, ENTITY_COUNT);
    assert!(elapsed < std::time::Duration::from_millis(100));

    println!("查詢 {} 個實體耗時: {:?}", ENTITY_COUNT, elapsed);
}

/// 測試序列化和反序列化
#[test]
fn test_serialization() {
    use serde_json;

    // 測試 Transform 序列化
    let transform = Transform::new(Vec3::new(100.0, 200.0, 0.0), 1, 45);

    let serialized = serde_json::to_string(&transform).unwrap();
    let deserialized: Transform = serde_json::from_str(&serialized).unwrap();

    assert_eq!(transform.position.x, deserialized.position.x);
    assert_eq!(transform.position.y, deserialized.position.y);
    assert_eq!(transform.facing, deserialized.facing);
    assert_eq!(transform.map_id, deserialized.map_id);

    // 測試 Player 序列化
    let player = Player::new("test_account", "TestPlayer", 12345);

    let player_serialized = serde_json::to_string(&player).unwrap();
    let player_deserialized: Player = serde_json::from_str(&player_serialized).unwrap();

    assert_eq!(player.account_name, player_deserialized.account_name);
    assert_eq!(player.character_name, player_deserialized.character_name);
    assert_eq!(player.player_id, player_deserialized.player_id);
}

/// 測試完整的小型遊戲場景
#[test]
fn test_small_game_scenario() {
    let mut world = World::new();

    // 創建玩家
    let player = world.spawn((
        Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        Player::new("player1", "Hero", 1),
        Mobile::default(),
        movement::Movement::new(150, 150, 5.0),
        ardor_uo::core::ecs::systems::combat::CombatStats {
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
        ardor_uo::core::ecs::systems::combat::CombatState::default(),
    ));

    // 創建怪物
    let monster = world.spawn((
        Transform::new(Vec3::new(120.0, 120.0, 0.0), 180, 0),
        Mobile::default(),
        ardor_uo::core::ecs::systems::combat::CombatStats {
            strength: 20,
            dexterity: 15,
            intelligence: 5,
            hit_points: 50,
            max_hit_points: 50,
            mana: 0,
            max_mana: 0,
            stamina: 40,
            max_stamina: 40,
            ..Default::default()
        },
        ardor_uo::core::ecs::systems::combat::CombatState::default(),
    ));

    // 創建物品
    let item = world.spawn((
        Transform::new(Vec3::new(110.0, 110.0, 0.0), 0, 0),
        Item::new(0x13B9, "Iron Sword"),
    ));

    // 檢查場景設置
    assert_eq!(world.entities().len(), 3);

    // 檢查玩家狀態
    let player_stats = world
        .get::<ardor_uo::core::ecs::systems::combat::CombatStats>(player.id())
        .unwrap();
    assert_eq!(player_stats.hit_points, 100);

    // 檢查怪物狀態
    let monster_stats = world
        .get::<ardor_uo::core::ecs::systems::combat::CombatStats>(monster.id())
        .unwrap();
    assert_eq!(monster_stats.hit_points, 50);

    // 檢查物品狀態
    let item_comp = world.get::<Item>(item.id()).unwrap();
    assert_eq!(item_comp.name, "Iron Sword");

    println!("小型遊戲場景測試完成");
    println!("玩家血量: {}", player_stats.hit_points);
    println!("怪物血量: {}", monster_stats.hit_points);
    println!("物品名稱: {}", item_comp.name);
}
