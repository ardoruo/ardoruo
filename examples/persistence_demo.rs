//! 持久化層使用示例
//!
//! 展示如何透過 `PersistenceStorage`（SQLite WAL 後端）使用
//! `EntityStore`、`AccountStore` 和 `IncrementalSaveManager`。

use ardor_uo::core::ecs::components::{Item, NetworkSync, Player, Tag, Transform};
use ardor_uo::persistence::incremental_save::IncrementalSaveConfig;
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};
use bevy_ecs::prelude::*;
use tempfile::tempdir;
use tokio::time::{Duration, sleep};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    info!("🚀 持久化層示例開始");

    let temp_dir = tempdir()?;
    let storage = PersistenceStorage::open(&StorageConfig::new(temp_dir.path()))?;

    demo_entity_repository(&storage).await?;
    demo_account_manager(&storage).await?;
    demo_incremental_save(&storage).await?;

    storage.flush().await?;
    info!("✅ 所有示例完成");
    Ok(())
}

async fn demo_entity_repository(
    storage: &PersistenceStorage,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("📦 實體倉庫示例開始");

    let entity_store = storage.entity_store();
    let mut world = World::new();

    let player_entity = world.spawn((
        Transform::new(glam::Vec3::new(100.0, 200.0, 0.0), 0, 0),
        Player::new("demo_account", "DemoPlayer", 1),
        Item::new(0x1234, "Iron Sword"),
        NetworkSync::default(),
        Tag::new("player"),
    ));

    let entity_id = player_entity.id().to_bits();
    info!("💾 保存實體...");
    entity_store.save_entity(player_entity.id(), &world)?;

    info!("📥 加載實體...");
    let mut new_world = World::new();
    let loaded_entity = entity_store.load_entity(entity_id, &mut new_world)?;

    let player = new_world.get::<Player>(loaded_entity).unwrap();
    info!(
        "✅ 加載的玩家: {} ({})",
        player.character_name, player.account_name
    );

    let item = new_world.get::<Item>(loaded_entity).unwrap();
    info!("✅ 加載的物品: {} (ID: 0x{:04X})", item.name, item.item_id);

    info!("🗑️ 刪除實體...");
    entity_store.delete_entity(entity_id)?;

    info!("✅ 實體倉庫示例完成");
    Ok(())
}

async fn demo_account_manager(
    storage: &PersistenceStorage,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("👤 帳號管理示例開始");

    let account_store = storage.account_store();

    info!("📝 創建帳號...");
    let account = account_store.create_account("demo_user", "password123", "demo@example.com")?;
    info!("✅ 帳號創建成功: {}", account.username);

    info!("🔐 驗證登入...");
    let auth_account = account_store.authenticate("demo_user", "password123", "127.0.0.1")?;
    info!("✅ 登入成功，會話金鑰: {:?}", auth_account.session_key);

    info!("🎭 創建角色...");
    let character = account_store.create_character("demo_user", "DemoCharacter", 1001)?;
    info!("✅ 角色創建成功: {}", character.name);

    info!("📊 獲取角色列表...");
    let characters = account_store.get_characters("demo_user", false)?;
    info!("✅ 角色數量: {}", characters.len());

    info!("🔑 更改密碼...");
    account_store.change_password("demo_user", "password123", "newpassword123")?;
    info!("✅ 密碼更改成功");

    info!("🚪 登出...");
    account_store.logout("demo_user")?;
    info!("✅ 登出成功");

    info!("✅ 帳號管理示例完成");
    Ok(())
}

async fn demo_incremental_save(
    storage: &PersistenceStorage,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("🔄 增量存檔示例開始");

    let entity_repo = storage.create_entity_repository();

    let config = IncrementalSaveConfig {
        batch_size: 3,
        flush_interval: Duration::from_secs(1),
        max_queue_size: 100,
        auto_save_interval: Duration::from_secs(30),
    };

    let mut save_manager = storage.create_incremental_save_manager(entity_repo, config);
    let mut world = World::new();

    info!("📝 標記實體變更...");
    for i in 1..=5 {
        let entity = world
            .spawn(Transform::new(
                glam::Vec3::new(i as f32 * 10.0, 0.0, 0.0),
                0,
                0,
            ))
            .id();
        save_manager
            .mark_entity_changed_with_world(entity, &world)
            .await?;
        info!("  標記實體 {} 為已變更", entity.to_bits());
    }

    info!("⏳ 等待自動刷新...");
    sleep(Duration::from_secs(2)).await;

    info!("💾 強制保存...");
    save_manager.force_save().await?;

    info!("📊 獲取統計信息...");
    let stats = save_manager.get_stats();
    info!("  變更隊列大小: {}", stats.changed_entities_count);
    info!("  最後刷新時間: {:?}", stats.last_flush_time);

    info!("🛑 關閉存檔管理器...");
    save_manager.shutdown().await?;

    info!("✅ 增量存檔示例完成");
    Ok(())
}
