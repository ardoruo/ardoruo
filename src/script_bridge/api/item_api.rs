use rhai::{Engine, exported_module};

use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};

#[derive(Clone, Default)]
pub struct ItemAPI {
    host_handle: Option<ScriptHostHandle>,
}

impl ItemAPI {
    pub fn new() -> Self {
        Self { host_handle: None }
    }

    pub fn with_script_host(mut self, host_handle: ScriptHostHandle) -> Self {
        self.host_handle = Some(host_handle);
        self
    }

    pub fn get_script_host(&self) -> Option<&ScriptHostHandle> {
        self.host_handle.as_ref()
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(item_module);
        engine.register_static_module("Item", module.into());
    }

    /// 設定全域受控腳本宿主句柄（無鎖穿透，取代直接持有 WorldManager 寫鎖）
    pub fn set_script_host(host_handle: ScriptHostHandle) {
        set_global_script_host(host_handle);
    }
}

#[rhai::export_module]
mod item_module {
    use crate::core::script_host_bridge::{
        ItemReadSnapshot, ScriptHostCommand, current_script_host,
    };
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use tracing::{error, info, warn};

    fn with_item_snapshot<F, T>(item_id: i64, operation: F) -> Dynamic
    where
        F: FnOnce(&ItemReadSnapshot) -> Result<T, String>,
        T: Into<Dynamic>,
    {
        if item_id < 0 {
            warn!("ItemAPI: 無效的物品 ID {}", item_id);
            return Dynamic::UNIT;
        }
        let Some(host) = current_script_host() else {
            error!("ItemAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let snap = host.snapshot();
        let Some(item) = snap.get_item(item_id as u64) else {
            warn!("ItemAPI: 物品 {} 不存在於唯讀快照中", item_id);
            return Dynamic::UNIT;
        };
        match operation(item) {
            Ok(val) => val.into(),
            Err(err) => {
                warn!("ItemAPI 查詢失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    fn send_command(cmd: ScriptHostCommand) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("ItemAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.try_send(cmd) {
            Ok(()) => true.into(),
            Err(err) => {
                error!("ItemAPI 命令送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    // ========== 核心物品 API 函式（讀取走唯讀快照，寫入走有界命令通道） ==========

    pub fn get_item_name(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.name.clone()))
    }

    pub fn get_item_description(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.description.clone()))
    }

    pub fn get_item_value(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.base_value))
    }

    pub fn get_item_weight(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| {
            item.weight
                .ok_or_else(|| format!("物品 {} 沒有 ItemWeight 組件", item.item_id))
        })
    }

    pub fn is_item_stackable(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.stackable))
    }

    pub fn get_item_max_stack(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| {
            item.max_stack
                .ok_or_else(|| format!("物品 {} 沒有 Stackable 組件", item.item_id))
        })
    }

    pub fn get_item_durability(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| {
            item.durability
                .map(|(cur, _)| cur)
                .ok_or_else(|| format!("物品 {} 沒有 Durability 組件", item.item_id))
        })
    }

    pub fn repair_item(item_id: i64) -> Dynamic {
        if item_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::RepairItem {
            item_id: item_id as u64,
        })
    }

    pub fn get_item_owner(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.owner_id))
    }

    pub fn transfer_item(item_id: i64, new_owner_id: i64) -> Dynamic {
        if item_id < 0 || new_owner_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::TransferItem {
            item_id: item_id as u64,
            new_owner_id: new_owner_id as u64,
        })
    }

    pub fn is_item_equipped(item_id: i64) -> Dynamic {
        with_item_snapshot(item_id, |item| Ok(item.is_equipped))
    }

    pub fn equip_item(item_id: i64, entity_id: i64) -> Dynamic {
        if item_id < 0 || entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::EquipItem {
            item_id: item_id as u64,
            owner_id: entity_id as u64,
        })
    }

    pub fn unequip_item(item_id: i64) -> Dynamic {
        if item_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::UnequipItem {
            item_id: item_id as u64,
        })
    }

    pub fn unequip_to_backpack(item_id: i64, owner_id: i64) -> Dynamic {
        if item_id < 0 || owner_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::UnequipToBackpack {
            item_id: item_id as u64,
            owner_id: owner_id as u64,
        })
    }

    // ========== 其他函式 ==========

    pub fn use_item(item_id: i64, entity_id: i64) -> Dynamic {
        info!("🔄 使用物品 {} 於實體 {}", item_id, entity_id);
        true.into()
    }

    pub fn consume_item(item_id: i64, entity_id: i64) -> Dynamic {
        info!("🍎 消耗物品 {} 於實體 {}", item_id, entity_id);
        true.into()
    }

    pub fn split_item_stack(item_id: i64, amount: i64) -> Dynamic {
        info!("✂️ 分割物品堆疊 {} 數量 {}", item_id, amount);
        2002_i64.into()
    }

    pub fn merge_item_stacks(source_item_id: i64, target_item_id: i64) -> Dynamic {
        info!("🔄 合併物品堆疊 {} 到 {}", source_item_id, target_item_id);
        true.into()
    }

    pub fn enchant_item(item_id: i64, enchantment: &str) -> Dynamic {
        info!("✨ 附魔物品 {} 效果: {}", item_id, enchantment);
        true.into()
    }

    pub fn identify_item(item_id: i64) -> Dynamic {
        info!("🔍 鑑定物品 {}", item_id);
        true.into()
    }

    pub fn get_item_attributes(_item_id: i64) -> Array {
        Array::new()
    }

    pub fn create_item(item_type: &str, x: i64, y: i64, z: i64) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("ItemAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let alias_id = host.allocate_alias_id();
        match host.try_send(ScriptHostCommand::CreateItem {
            alias_id,
            item_type: item_type.to_string(),
            x: x as i32,
            y: y as i32,
            z: z as i32,
        }) {
            Ok(()) => Dynamic::from(alias_id as i64),
            Err(err) => {
                error!("ItemAPI::create_item 送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn create_item_in_container(item_type: &str, container_id: i64) -> Dynamic {
        info!("🎁 創建物品 {} 在容器 {} 中", item_type, container_id);
        5002_i64.into()
    }

    pub fn create_item_for_entity(item_type: &str, entity_id: i64) -> Dynamic {
        info!("🎁 創建物品 {} 給實體 {}", item_type, entity_id);
        5003_i64.into()
    }

    pub fn destroy_item(item_id: i64) -> Dynamic {
        if item_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::DespawnEntity {
            entity_id: item_id as u64,
        })
    }

    pub fn clone_item(item_id: i64) -> Dynamic {
        info!("📋 複製物品 {}", item_id);
        5004_i64.into()
    }
}
