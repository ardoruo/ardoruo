#!/bin/bash

echo "🚀 测试自动保存功能..."

# 清理旧的数据库文件
rm -rf database/test_auto_save 2>/dev/null
mkdir -p database/test_auto_save

# 创建测试配置文件
cat > test_settings.toml << 'EOF'
[server]
host = "127.0.0.1"
port = 2594
max_connections = 100
tick_rate = 40
name = "AutoSaveTest"
timezone = 8

[database]
path = "database/test_auto_save/world_data.sled"
EOF

echo "📁 创建测试数据库目录..."

# 创建测试脚本目录
mkdir -p scripts/test_auto_save

# 创建测试脚本
cat > scripts/test_auto_save/test_auto_save.rhai << 'EOF'
print("✅ 测试脚本加载成功");

// 测试实体创建
let entity_id = create_entity("测试玩家");
print("创建实体: " + entity_id);

// 设置实体位置
set_entity_position(entity_id, 100.0, 200.0, 10.0);

// 获取实体位置
let pos = get_entity_position(entity_id);
print("实体位置: " + pos);

// 等待一段时间模拟游戏运行
sleep(2000);

print("🔄 测试完成，等待自动保存...");
EOF

echo "📝 创建测试脚本..."

# 修改main.rs以使用测试配置
cp src/main.rs src/main.rs.backup.auto_save

# 创建一个简化的测试服务器
cat > src/main.rs.test_auto_save << 'EOF'
mod core;
mod infra;
mod network;
mod persistence;
mod script_bridge;

use crate::core::database::ArdorDb;
use crate::core::world_manager::WorldManager;
use crate::infra::config::Config;
use crate::persistence::account_manager::AccountManager;
use crate::persistence::entity_repository::EntityRepository;
use crate::persistence::incremental_save::IncrementalSaveManager;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::sleep;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .with_writer(std::io::stdout)
        .init();
    
    info!("🔥 自动保存测试服务器启动...");
    
    // 使用测试配置
    let config = Config::load("test_settings.toml");
    
    let db = Arc::new(ArdorDb::new(&config.database.path));
    
    let entity_repository = Arc::new(EntityRepository::new(Arc::new(db.inner().clone())));
    let account_manager = Arc::new(AccountManager::new(Arc::new(db.inner().clone())));
    
    // 创建增量保存管理器，设置较短的自动保存间隔用于测试
    let save_config = crate::persistence::incremental_save::IncrementalSaveConfig {
        auto_save_interval: Duration::from_secs(10), // 10秒自动保存
        ..Default::default()
    };
    
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        Arc::new(db.inner().clone()),
        (*entity_repository).clone(),
        save_config,
    )));
    
    let world_manager = WorldManager::new(&config.server.name, 0)
        .with_entity_repository(entity_repository.clone())
        .with_save_manager(save_manager.clone());
    
    info!("✅ 持久化层初始化完成");
    
    // 启动世界管理器
    world_manager.start();
    info!("🌍 游戏世界已启动");
    
    // 创建一些测试实体
    info!("👥 创建测试实体...");
    for i in 1..=5 {
        let entity_id = world_manager.spawn_npc(format!("测试NPC{}", i), 100 + i);
        info!("  创建实体 {}: {}", i, entity_id);
    }
    
    info!("⏳ 等待自动保存触发（10秒间隔）...");
    
    // 运行一段时间，让自动保存触发
    for i in 1..=3 {
        sleep(Duration::from_secs(10)).await;
        info!("⏰ 已运行 {}0 秒，自动保存应该已触发 {} 次", i, i);
        
        // 检查数据库文件大小
        let db_size = std::fs::metadata(&config.database.path)
            .map(|m| m.len())
            .unwrap_or(0);
        info!("💾 数据库文件大小: {} 字节", db_size);
    }
    
    // 手动触发保存
    info!("🔄 手动触发保存...");
    {
        let mut save_manager = save_manager.lock().unwrap();
        if let Err(e) = save_manager.force_save().await {
            error!("❌ 手动保存失败: {}", e);
        } else {
            info!("✅ 手动保存成功");
        }
    }
    
    // 检查最终状态
    let final_db_size = std::fs::metadata(&config.database.path)
        .map(|m| m.len())
        .unwrap_or(0);
    
    info!("📊 测试完成!");
    info!("   最终数据库大小: {} 字节", final_db_size);
    
    if final_db_size > 0 {
        info!("✅ 自动保存功能测试成功!");
    } else {
        error!("❌ 自动保存功能测试失败: 数据库为空");
    }
    
    Ok(())
}
EOF

echo "📦 编译测试服务器..."
mv src/main.rs.test_auto_save src/main.rs
cargo build --release --bin ardor-uo 2>&1 | tail -5

if [ $? -eq 0 ]; then
    echo "🚀 启动测试服务器..."
    timeout 40 ./target/release/ardor-uo 2>&1 | grep -E "INFO|ERROR|✅|❌|💾|⏰|🔥|🌍|👥|⏳|🔄|📊"
    
    echo ""
    echo "🔍 检查数据库文件..."
    ls -la database/test_auto_save/
    
    # 检查数据库内容
    if [ -f "database/test_auto_save/world_data.sled" ]; then
        echo "✅ 数据库文件已创建"
        echo "📊 数据库信息:"
        sled stats database/test_auto_save/world_data.sled 2>/dev/null || echo "无法获取数据库统计信息"
    else
        echo "❌ 数据库文件未创建"
    fi
else
    echo "❌ 编译失败"
fi

# 恢复原始文件
echo "🔄 恢复原始文件..."
mv src/main.rs.backup.auto_save src/main.rs 2>/dev/null

# 清理
rm -f test_settings.toml
rm -rf scripts/test_auto_save 2>/dev/null

echo "✅ 自动保存测试完成"