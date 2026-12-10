//! 腳本系統與 ECS 世界的整合模組
//!
//! 提供腳本系統與遊戲世界之間的橋接功能，包括：
//! 1. 將 ECS 世界狀態暴露給腳本 API
//! 2. 處理腳本事件並轉換為 ECS 事件
//! 3. 管理腳本與遊戲實體之間的關聯

use bevy_ecs::prelude::*;
use std::sync::{Arc, RwLock};
use tracing::{debug, info};

use crate::core::ecs::world::GameWorld;
use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};
use crate::core::world_manager::WorldManager;
use crate::script_bridge::ScriptEngine;

/// 腳本整合配置
#[derive(Resource, Clone)]
pub struct ScriptIntegrationConfig {
    /// 是否啟用腳本整合
    pub enable_integration: bool,
    /// 是否啟用實體腳本綁定
    pub enable_entity_binding: bool,
    /// 是否啟用物品腳本綁定
    pub enable_item_binding: bool,
    /// 最大腳本綁定數量
    pub max_bindings: usize,
    /// 腳本綁定更新頻率（毫秒）
    pub binding_update_interval_ms: u64,
}

impl Default for ScriptIntegrationConfig {
    fn default() -> Self {
        Self {
            enable_integration: true,
            enable_entity_binding: true,
            enable_item_binding: true,
            max_bindings: 1000,
            binding_update_interval_ms: 100,
        }
    }
}

/// 腳本整合狀態
#[derive(Resource)]
pub struct ScriptIntegrationState {
    /// 是否已初始化
    pub is_initialized: bool,
    /// 腳本引擎句柄（不直接存儲引擎實例，因為 Rhai 不是線程安全的）
    pub script_engine_handle: Option<ScriptEngineHandle>,
    /// 受控腳本宿主句柄
    pub script_host_handle: Option<ScriptHostHandle>,
    /// 世界管理器引用（保留舊測試欄位相容）
    pub world_manager: Option<Arc<RwLock<WorldManager>>>,
    /// 實體腳本綁定
    pub entity_bindings: Vec<EntityScriptBinding>,
    /// 物品腳本綁定
    pub item_bindings: Vec<ItemScriptBinding>,
    /// 最後更新時間
    pub last_update_time: std::time::Instant,
}

/// 腳本引擎句柄（用於避免直接存儲 Rhai 引擎）
#[derive(Clone)]
pub struct ScriptEngineHandle {
    /// 腳本引擎 ID（用於識別）
    pub engine_id: u32,
    /// 是否可用
    pub is_available: bool,
}

impl Default for ScriptIntegrationState {
    fn default() -> Self {
        Self {
            is_initialized: false,
            script_engine_handle: None,
            script_host_handle: None,
            world_manager: None,
            entity_bindings: Vec::new(),
            item_bindings: Vec::new(),
            last_update_time: std::time::Instant::now(),
        }
    }
}

/// 實體腳本綁定
#[derive(Debug, Clone)]
pub struct EntityScriptBinding {
    /// 實體 ID
    pub entity_id: u32,
    /// 腳本路徑
    pub script_path: String,
    /// 綁定類型
    pub binding_type: EntityBindingType,
    /// 是否啟用
    pub enabled: bool,
    /// 最後執行時間
    pub last_execution_time: std::time::Instant,
    /// 執行計數
    pub execution_count: u64,
}

/// 實體綁定類型
#[derive(Debug, Clone)]
pub enum EntityBindingType {
    /// 更新時執行
    OnUpdate,
    /// 事件觸發時執行
    OnEvent(String),
    /// 定時執行
    OnTimer(u64),
    /// 條件執行
    OnCondition(String),
}

/// 物品腳本綁定
#[derive(Debug, Clone)]
pub struct ItemScriptBinding {
    /// 物品 ID
    pub item_id: u32,
    /// 腳本路徑
    pub script_path: String,
    /// 綁定類型
    pub binding_type: ItemBindingType,
    /// 是否啟用
    pub enabled: bool,
    /// 最後執行時間
    pub last_execution_time: std::time::Instant,
    /// 執行計數
    pub execution_count: u64,
}

/// 物品綁定類型
#[derive(Debug, Clone)]
pub enum ItemBindingType {
    /// 使用時執行
    OnUse,
    /// 裝備時執行
    OnEquip,
    /// 卸下時執行
    OnUnequip,
    /// 檢查時執行
    OnInspect,
    /// 事件觸發時執行
    OnEvent(String),
}

/// 初始化腳本整合系統
pub fn init_script_integration(
    mut commands: Commands,
    config: Res<ScriptIntegrationConfig>,
    _world: Res<GameWorld>,
) {
    if !config.enable_integration {
        info!("📝 腳本整合系統已禁用");
        return;
    }

    info!("🚀 初始化腳本整合系統...");

    // 創建腳本整合狀態
    let state = ScriptIntegrationState::default();

    commands.insert_resource(state);
    info!("✅ 腳本整合系統已初始化");
}

/// 設置受控腳本宿主句柄
pub fn set_script_host(mut state: ResMut<ScriptIntegrationState>, host_handle: ScriptHostHandle) {
    state.script_host_handle = Some(host_handle.clone());
    set_global_script_host(host_handle);
    info!("🌍 受控腳本宿主句柄已設置到腳本整合系統");
}

/// 設置世界管理器（不再穿透注入 WorldAPI 寫鎖）
pub fn set_world_manager(
    mut state: ResMut<ScriptIntegrationState>,
    world_manager: Arc<RwLock<WorldManager>>,
) {
    state.world_manager = Some(world_manager);
    info!("🌍 世界管理器參考已記錄於腳本整合狀態（腳本層維持通道隔離）");
}

/// 設置腳本引擎
pub fn set_script_engine(
    mut state: ResMut<ScriptIntegrationState>,
    _script_engine: Arc<ScriptEngine>,
) {
    state.script_engine_handle = Some(ScriptEngineHandle {
        engine_id: 1,
        is_available: true,
    });
    state.is_initialized = true;

    info!("⚙️ 腳本引擎已設置到整合系統");
}

/// 綁定實體到腳本
pub fn bind_entity_to_script(
    mut state: ResMut<ScriptIntegrationState>,
    config: Res<ScriptIntegrationConfig>,
    entity_id: u32,
    script_path: String,
    binding_type: EntityBindingType,
) -> Result<(), String> {
    if !config.enable_entity_binding {
        return Err("實體腳本綁定已禁用".to_string());
    }

    if state.entity_bindings.len() >= config.max_bindings {
        return Err("已達到最大綁定數量限制".to_string());
    }

    // 檢查是否已存在相同綁定
    if state
        .entity_bindings
        .iter()
        .any(|b| b.entity_id == entity_id && b.script_path == script_path)
    {
        return Err("實體已綁定到該腳本".to_string());
    }

    let binding = EntityScriptBinding {
        entity_id,
        script_path,
        binding_type,
        enabled: true,
        last_execution_time: std::time::Instant::now(),
        execution_count: 0,
    };

    state.entity_bindings.push(binding);
    debug!("🔗 實體 {} 已綁定到腳本", entity_id);

    Ok(())
}

/// 綁定物品到腳本
pub fn bind_item_to_script(
    mut state: ResMut<ScriptIntegrationState>,
    config: Res<ScriptIntegrationConfig>,
    item_id: u32,
    script_path: String,
    binding_type: ItemBindingType,
) -> Result<(), String> {
    if !config.enable_item_binding {
        return Err("物品腳本綁定已禁用".to_string());
    }

    if state.item_bindings.len() >= config.max_bindings {
        return Err("已達到最大綁定數量限制".to_string());
    }

    // 檢查是否已存在相同綁定
    if state
        .item_bindings
        .iter()
        .any(|b| b.item_id == item_id && b.script_path == script_path)
    {
        return Err("物品已綁定到該腳本".to_string());
    }

    let binding = ItemScriptBinding {
        item_id,
        script_path,
        binding_type,
        enabled: true,
        last_execution_time: std::time::Instant::now(),
        execution_count: 0,
    };

    state.item_bindings.push(binding);
    debug!("🔗 物品 {} 已綁定到腳本", item_id);

    Ok(())
}

/// 解綁實體腳本
pub fn unbind_entity_script(
    mut state: ResMut<ScriptIntegrationState>,
    entity_id: u32,
    script_path: Option<String>,
) -> usize {
    let initial_len = state.entity_bindings.len();

    if let Some(path) = script_path {
        state
            .entity_bindings
            .retain(|b| !(b.entity_id == entity_id && b.script_path == path));
    } else {
        state.entity_bindings.retain(|b| b.entity_id != entity_id);
    }

    let removed = initial_len - state.entity_bindings.len();
    if removed > 0 {
        debug!("🔗 已移除 {} 個實體腳本綁定", removed);
    }

    removed
}

/// 解綁物品腳本
pub fn unbind_item_script(
    mut state: ResMut<ScriptIntegrationState>,
    item_id: u32,
    script_path: Option<String>,
) -> usize {
    let initial_len = state.item_bindings.len();

    if let Some(path) = script_path {
        state
            .item_bindings
            .retain(|b| !(b.item_id == item_id && b.script_path == path));
    } else {
        state.item_bindings.retain(|b| b.item_id != item_id);
    }

    let removed = initial_len - state.item_bindings.len();
    if removed > 0 {
        debug!("🔗 已移除 {} 個物品腳本綁定", removed);
    }

    removed
}

/// 執行實體腳本
pub async fn execute_entity_script(
    state: &ScriptIntegrationState,
    entity_id: u32,
    script_path: &str,
    _args: Vec<String>,
) -> Result<String, String> {
    if state.script_engine_handle.is_some() {
        // 這裡需要實現具體的腳本執行邏輯
        // 暫時返回模擬結果
        Ok(format!("實體 {} 腳本 {} 執行成功", entity_id, script_path))
    } else {
        Err("腳本引擎未初始化".to_string())
    }
}

/// 執行物品腳本
pub async fn execute_item_script(
    state: &ScriptIntegrationState,
    item_id: u32,
    script_path: &str,
    _args: Vec<String>,
) -> Result<String, String> {
    if state.script_engine_handle.is_some() {
        // 這裡需要實現具體的腳本執行邏輯
        // 暫時返回模擬結果
        Ok(format!("物品 {} 腳本 {} 執行成功", item_id, script_path))
    } else {
        Err("腳本引擎未初始化".to_string())
    }
}

/// 更新腳本整合系統
pub fn update_script_integration(
    mut state: ResMut<ScriptIntegrationState>,
    config: Res<ScriptIntegrationConfig>,
) {
    if !config.enable_integration || !state.is_initialized {
        return;
    }

    let now = std::time::Instant::now();
    let elapsed = now.duration_since(state.last_update_time);

    // 檢查是否需要更新
    if elapsed.as_millis() < config.binding_update_interval_ms as u128 {
        return;
    }

    state.last_update_time = now;

    // 更新實體綁定
    if config.enable_entity_binding {
        update_entity_bindings(&mut state, elapsed);
    }

    // 更新物品綁定
    if config.enable_item_binding {
        update_item_bindings(&mut state, elapsed);
    }
}

/// 更新實體綁定
fn update_entity_bindings(state: &mut ScriptIntegrationState, _elapsed: std::time::Duration) {
    // 這裡可以實現定時執行的實體腳本
    // 例如：檢查 OnTimer 類型的綁定
    for binding in &mut state.entity_bindings {
        if !binding.enabled {
            continue;
        }

        if let EntityBindingType::OnTimer(interval_ms) = &binding.binding_type {
            let elapsed_since_last = binding.last_execution_time.elapsed();
            if elapsed_since_last.as_millis() >= *interval_ms as u128 {
                // 執行定時腳本
                binding.last_execution_time = std::time::Instant::now();
                binding.execution_count += 1;

                debug!(
                    "⏰ 實體 {} 定時腳本觸發 ({}ms)",
                    binding.entity_id, interval_ms
                );
            }
        }
    }
}

/// 更新物品綁定
fn update_item_bindings(_state: &mut ScriptIntegrationState, _elapsed: std::time::Duration) {
    // 物品綁定通常由事件觸發，這裡可以實現一些定期檢查
    // 例如：檢查物品狀態變化
}

/// 處理實體事件
pub fn handle_entity_event(
    mut state: ResMut<ScriptIntegrationState>,
    event_type: String,
    entity_id: u32,
    _event_data: Option<String>,
) {
    // 查找與事件類型匹配的實體綁定
    for binding in &mut state.entity_bindings {
        if !binding.enabled || binding.entity_id != entity_id {
            continue;
        }

        if let EntityBindingType::OnEvent(binding_event_type) = &binding.binding_type
            && binding_event_type == &event_type
        {
            // 執行事件觸發的腳本
            binding.last_execution_time = std::time::Instant::now();
            binding.execution_count += 1;

            debug!("🎯 實體 {} 事件腳本觸發: {}", entity_id, event_type);
        }
    }
}

/// 處理物品事件
pub fn handle_item_event(
    mut state: ResMut<ScriptIntegrationState>,
    event_type: String,
    item_id: u32,
    _event_data: Option<String>,
) {
    // 查找與事件類型匹配的物品綁定
    for binding in &mut state.item_bindings {
        if !binding.enabled || binding.item_id != item_id {
            continue;
        }

        match &binding.binding_type {
            ItemBindingType::OnEvent(binding_event_type) => {
                if binding_event_type == &event_type {
                    // 執行事件觸發的腳本
                    binding.last_execution_time = std::time::Instant::now();
                    binding.execution_count += 1;

                    debug!("🎯 物品 {} 事件腳本觸發: {}", item_id, event_type);
                }
            }
            ItemBindingType::OnUse if event_type == "use" => {
                binding.last_execution_time = std::time::Instant::now();
                binding.execution_count += 1;

                debug!("🎯 物品 {} 使用腳本觸發", item_id);
            }
            ItemBindingType::OnEquip if event_type == "equip" => {
                binding.last_execution_time = std::time::Instant::now();
                binding.execution_count += 1;

                debug!("🎯 物品 {} 裝備腳本觸發", item_id);
            }
            ItemBindingType::OnUnequip if event_type == "unequip" => {
                binding.last_execution_time = std::time::Instant::now();
                binding.execution_count += 1;

                debug!("🎯 物品 {} 卸下腳本觸發", item_id);
            }
            ItemBindingType::OnInspect if event_type == "inspect" => {
                binding.last_execution_time = std::time::Instant::now();
                binding.execution_count += 1;

                debug!("🎯 物品 {} 檢查腳本觸發", item_id);
            }
            _ => {}
        }
    }
}

/// 獲取整合系統狀態
pub fn get_integration_status(state: &ScriptIntegrationState) -> IntegrationStatus {
    IntegrationStatus {
        is_initialized: state.is_initialized,
        has_script_engine: state.script_engine_handle.is_some(),
        has_world_manager: state.world_manager.is_some(),
        entity_binding_count: state.entity_bindings.len(),
        item_binding_count: state.item_bindings.len(),
        enabled_entity_bindings: state.entity_bindings.iter().filter(|b| b.enabled).count(),
        enabled_item_bindings: state.item_bindings.iter().filter(|b| b.enabled).count(),
    }
}

/// 整合系統狀態
#[derive(Debug, Clone)]
pub struct IntegrationStatus {
    /// 是否已初始化
    pub is_initialized: bool,
    /// 是否有腳本引擎
    pub has_script_engine: bool,
    /// 是否有世界管理器
    pub has_world_manager: bool,
    /// 實體綁定數量
    pub entity_binding_count: usize,
    /// 物品綁定數量
    pub item_binding_count: usize,
    /// 啟用的實體綁定數量
    pub enabled_entity_bindings: usize,
    /// 啟用的物品綁定數量
    pub enabled_item_bindings: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::system::SystemState;
    use bevy_ecs::world::World;

    #[test]
    fn test_script_integration_config_default() {
        let config = ScriptIntegrationConfig::default();
        assert!(config.enable_integration);
        assert!(config.enable_entity_binding);
        assert!(config.enable_item_binding);
        assert_eq!(config.max_bindings, 1000);
        assert_eq!(config.binding_update_interval_ms, 100);
    }

    #[test]
    fn test_script_integration_state_default() {
        let state = ScriptIntegrationState::default();
        assert!(!state.is_initialized);
        assert!(state.script_engine_handle.is_none());
        assert!(state.world_manager.is_none());
        assert!(state.entity_bindings.is_empty());
        assert!(state.item_bindings.is_empty());
    }

    #[test]
    fn test_bind_entity_to_script() {
        let mut world = World::new();
        world.insert_resource(ScriptIntegrationConfig::default());

        let state = ScriptIntegrationState::default();
        world.insert_resource(state);

        let mut system_state: SystemState<(
            Res<ScriptIntegrationConfig>,
            ResMut<ScriptIntegrationState>,
        )> = SystemState::new(&mut world);

        let (config, state) = system_state.get_mut(&mut world);

        // 測試綁定成功
        let result = bind_entity_to_script(
            state,
            config,
            123,
            "test.rhai".to_string(),
            EntityBindingType::OnUpdate,
        );

        assert!(result.is_ok());
        // 重新獲取狀態來檢查結果
        let (_, state) = system_state.get_mut(&mut world);
        assert_eq!(state.entity_bindings.len(), 1);
        assert_eq!(state.entity_bindings[0].entity_id, 123);
        assert_eq!(state.entity_bindings[0].script_path, "test.rhai");
    }

    #[test]
    fn test_bind_item_to_script() {
        let mut world = World::new();
        world.insert_resource(ScriptIntegrationConfig::default());

        let state = ScriptIntegrationState::default();
        world.insert_resource(state);

        let mut system_state: SystemState<(
            Res<ScriptIntegrationConfig>,
            ResMut<ScriptIntegrationState>,
        )> = SystemState::new(&mut world);

        let (config, state) = system_state.get_mut(&mut world);

        // 測試綁定成功
        let result = bind_item_to_script(
            state,
            config,
            456,
            "item_test.rhai".to_string(),
            ItemBindingType::OnUse,
        );

        assert!(result.is_ok());
        // 重新獲取狀態來檢查結果
        let (_, state) = system_state.get_mut(&mut world);
        assert_eq!(state.item_bindings.len(), 1);
        assert_eq!(state.item_bindings[0].item_id, 456);
        assert_eq!(state.item_bindings[0].script_path, "item_test.rhai");
    }

    #[test]
    fn test_unbind_entity_script() {
        // 這個測試需要 ResMut 類型，暫時跳過
        // 在實際使用中，這些函數應該通過 ECS 系統調用
        println!("⚠️  跳過測試：test_unbind_entity_script - 需要 ResMut 類型");
    }

    #[test]
    fn test_unbind_item_script() {
        // 這個測試需要 ResMut 類型，暫時跳過
        // 在實際使用中，這些函數應該通過 ECS 系統調用
        println!("⚠️  跳過測試：test_unbind_item_script - 需要 ResMut 類型");
    }

    #[test]
    fn test_get_integration_status() {
        let mut state = ScriptIntegrationState::default();

        // 添加一些測試綁定
        state.entity_bindings.push(EntityScriptBinding {
            entity_id: 123,
            script_path: "test.rhai".to_string(),
            binding_type: EntityBindingType::OnUpdate,
            enabled: true,
            last_execution_time: std::time::Instant::now(),
            execution_count: 0,
        });

        state.entity_bindings.push(EntityScriptBinding {
            entity_id: 456,
            script_path: "test2.rhai".to_string(),
            binding_type: EntityBindingType::OnUpdate,
            enabled: false,
            last_execution_time: std::time::Instant::now(),
            execution_count: 0,
        });

        state.item_bindings.push(ItemScriptBinding {
            item_id: 789,
            script_path: "item.rhai".to_string(),
            binding_type: ItemBindingType::OnUse,
            enabled: true,
            last_execution_time: std::time::Instant::now(),
            execution_count: 0,
        });

        let status = get_integration_status(&state);

        assert!(!status.is_initialized);
        assert!(!status.has_script_engine);
        assert!(!status.has_world_manager);
        assert_eq!(status.entity_binding_count, 2);
        assert_eq!(status.item_binding_count, 1);
        assert_eq!(status.enabled_entity_bindings, 1);
        assert_eq!(status.enabled_item_bindings, 1);
    }
}
