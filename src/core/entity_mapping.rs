//!
//! 實體映射系統，用於管理網絡序列號與 ECS 實體之間的映射關係。
//!

use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use tracing::{debug, info, warn};

/// 動態 NPC／怪物自動分配序列號起點（避開資料庫玩家 `character_id` 低區間，並低於 `MOBILE_SERIAL_END`）
pub const DYNAMIC_MOBILE_SERIAL_START: u32 = 0x0100_0000;
/// 物品序列號起始值（`0x4000_0000` 位元為 ClassicUO 的 Item 標記）
pub const ITEM_SERIAL_START: u32 = 0x4100_0000;
/// 物品序列號上限
pub const ITEM_SERIAL_END: u32 = 0x7FFE_FFFF;
/// Mobile 序列號上限（`>= 0x4000_0000` 會被客戶端視為物品）
pub const MOBILE_SERIAL_END: u32 = 0x3FFF_FFFF;

/// 實體映射管理器
#[derive(Resource)]
pub struct EntityMappingManager {
    /// 序列號到實體的映射
    serial_to_entity: HashMap<u32, Entity>,
    /// 實體到序列號的映射
    entity_to_serial: HashMap<Entity, u32>,
    /// 下一個可用的 Mobile 序列號
    next_serial: AtomicU32,
    /// 下一個可用的物品序列號
    next_item_serial: AtomicU32,
    /// Mobile 最大序列號
    max_serial: u32,
}

impl Default for EntityMappingManager {
    fn default() -> Self {
        Self {
            serial_to_entity: HashMap::new(),
            entity_to_serial: HashMap::new(),
            next_serial: AtomicU32::new(DYNAMIC_MOBILE_SERIAL_START), // 避開玩家 character_id 低區間，0 保留給無效實體
            next_item_serial: AtomicU32::new(ITEM_SERIAL_START),
            max_serial: MOBILE_SERIAL_END,
        }
    }
}

impl EntityMappingManager {
    /// 創建新的實體映射管理器
    pub fn new() -> Self {
        Self::default()
    }

    /// 設置最大序列號
    pub fn with_max_serial(mut self, max_serial: u32) -> Self {
        self.max_serial = max_serial;
        if self.next_serial.load(Ordering::Relaxed) > max_serial {
            self.next_serial.store(1, Ordering::Relaxed);
        }
        self
    }

    /// 註冊實體並分配序列號
    pub fn register_entity(&mut self, entity: Entity) -> u32 {
        // 檢查是否已經註冊
        if let Some(&serial) = self.entity_to_serial.get(&entity) {
            warn!("實體 {:?} 已經註冊，序列號: {}", entity, serial);
            return serial;
        }

        // 分配新的序列號
        let serial = self.allocate_serial();

        // 註冊映射
        self.serial_to_entity.insert(serial, entity);
        self.entity_to_serial.insert(entity, serial);

        debug!("註冊實體 {:?} -> 序列號 {}", entity, serial);
        serial
    }

    /// 分配新的物品序列號（落在 [`ITEM_SERIAL_START`, `ITEM_SERIAL_END`] 區間）。
    ///
    /// ClassicUO 以 `serial >= 0x4000_0000` 判定為 Item，若物品沿用 Mobile 區間
    /// 序列號，客戶端會把它當成 Mobile 建立而完全看不到。
    pub fn allocate_item_serial(&self) -> Option<u32> {
        let range = u64::from(ITEM_SERIAL_END - ITEM_SERIAL_START) + 1;
        let mut current = self.next_item_serial.load(Ordering::Relaxed);
        for _ in 0..1024 {
            let offset = u64::from(current.wrapping_sub(ITEM_SERIAL_START)) % range;
            let serial = ITEM_SERIAL_START + offset as u32;
            current = if current >= ITEM_SERIAL_END {
                ITEM_SERIAL_START
            } else {
                current + 1
            };
            if !self.serial_to_entity.contains_key(&serial) {
                self.next_item_serial.store(current, Ordering::Relaxed);
                return Some(serial);
            }
        }
        None
    }

    /// 將下一個物品序列號游標推進至至少 `serial + 1`。
    ///
    /// 還原持久化物品時會沿用既有序列號；若游標未同步推進，後續自動分配
    /// 會重新掃到仍在資料庫中的號碼，造成「序列號已經被使用」衝突並被迫改配。
    pub fn advance_item_serial_past(&mut self, serial: u32) {
        if !(ITEM_SERIAL_START..=ITEM_SERIAL_END).contains(&serial) {
            return;
        }
        let next = if serial >= ITEM_SERIAL_END {
            ITEM_SERIAL_START
        } else {
            serial.wrapping_add(1)
        };
        let current = self.next_item_serial.load(Ordering::Relaxed);
        if serial >= current {
            self.next_item_serial.store(next, Ordering::Relaxed);
        }
    }

    /// 以物品序列號區間註冊實體（供 `Item` 實體使用）。
    pub fn register_item(&mut self, entity: Entity) -> u32 {
        if let Some(&serial) = self.entity_to_serial.get(&entity) {
            warn!("實體 {:?} 已經註冊，序列號: {}", entity, serial);
            return serial;
        }

        let Some(serial) = self.allocate_item_serial() else {
            warn!(
                "物品序列號區間已用盡，實體 {:?} 退回 Mobile 序列號（客戶端可能無法顯示）",
                entity
            );
            return self.register_entity(entity);
        };

        self.serial_to_entity.insert(serial, entity);
        self.entity_to_serial.insert(entity, serial);
        debug!("註冊物品實體 {:?} -> 序列號 0x{:08X}", entity, serial);
        serial
    }

    /// 使用指定的序列號註冊實體
    pub fn register_entity_with_serial(&mut self, entity: Entity, serial: u32) -> bool {
        // 檢查序列號是否已被使用
        if self.serial_to_entity.contains_key(&serial) {
            warn!("序列號 {} 已經被使用", serial);
            return false;
        }

        // 檢查實體是否已經註冊
        if self.entity_to_serial.contains_key(&entity) {
            warn!("實體 {:?} 已經註冊", entity);
            return false;
        }

        // 註冊映射
        self.serial_to_entity.insert(serial, entity);
        self.entity_to_serial.insert(entity, serial);
        // 沿用持久化序列號時同步推動物件游標，避免後續自動分配重撞既有號碼。
        self.advance_item_serial_past(serial);

        debug!("使用指定序列號註冊實體 {:?} -> {}", entity, serial);
        true
    }

    /// 取消註冊實體（冪等操作：若實體先前已被業務流程取消註冊，僅記錄 debug 並回傳 `None`）
    pub fn unregister_entity(&mut self, entity: Entity) -> Option<u32> {
        if let Some(serial) = self.entity_to_serial.remove(&entity) {
            self.serial_to_entity.remove(&serial);
            debug!("取消註冊實體 {:?} (序列號: {})", entity, serial);
            Some(serial)
        } else {
            debug!("略過取消註冊已不在映射表中的實體 {:?}", entity);
            None
        }
    }

    /// 依序列號取消註冊映射（用於清理已銷毀或孤兒實體殘留的序列號佔用）
    pub fn unregister_serial(&mut self, serial: u32) -> Option<Entity> {
        if let Some(entity) = self.serial_to_entity.remove(&serial) {
            if self.entity_to_serial.get(&entity).copied() == Some(serial) {
                self.entity_to_serial.remove(&entity);
            }
            debug!("取消註冊序列號 0x{:08X} (實體: {:?})", serial, entity);
            Some(entity)
        } else {
            None
        }
    }

    /// 根據序列號獲取實體
    pub fn get_entity(&self, serial: u32) -> Option<Entity> {
        self.serial_to_entity.get(&serial).copied()
    }

    /// 根據實體獲取序列號
    pub fn get_serial(&self, entity: Entity) -> Option<u32> {
        self.entity_to_serial.get(&entity).copied()
    }

    /// 檢查序列號是否存在
    pub fn has_serial(&self, serial: u32) -> bool {
        self.serial_to_entity.contains_key(&serial)
    }

    /// 檢查實體是否已註冊
    pub fn has_entity(&self, entity: Entity) -> bool {
        self.entity_to_serial.contains_key(&entity)
    }

    /// 分配新的序列號
    fn allocate_serial(&self) -> u32 {
        let mut current = self.next_serial.load(Ordering::Relaxed);
        loop {
            let next = if current >= self.max_serial {
                1 // 循環使用
            } else {
                current + 1
            };

            match self.next_serial.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                // 已被指定序列號（玩家／持久化實體）占用時繼續往下掃描，確保唯一。
                Ok(_) if !self.serial_to_entity.contains_key(&current) => return current,
                Ok(_) => current = next,
                Err(actual) => current = actual,
            }
        }
    }

    /// 獲取已註冊的實體數量
    pub fn entity_count(&self) -> usize {
        self.entity_to_serial.len()
    }

    /// 清理無效的實體映射
    pub fn cleanup_invalid_entities(&mut self, world: &World) -> usize {
        let mut removed_count = 0;
        let entities_to_remove: Vec<Entity> = self
            .entity_to_serial
            .keys()
            .filter(|&&entity| !world.entities().contains(entity))
            .copied()
            .collect();

        for entity in entities_to_remove {
            if let Some(serial) = self.unregister_entity(entity) {
                debug!("清理無效實體映射: {:?} (序列號: {})", entity, serial);
                removed_count += 1;
            }
        }

        if removed_count > 0 {
            info!("清理了 {} 個無效實體映射", removed_count);
        }

        removed_count
    }

    /// 獲取所有註冊的實體
    pub fn get_all_entities(&self) -> Vec<Entity> {
        self.entity_to_serial.keys().copied().collect()
    }

    /// 獲取所有序列號
    pub fn get_all_serials(&self) -> Vec<u32> {
        self.serial_to_entity.keys().copied().collect()
    }
}

/// 實體映射組件，用於標記需要網絡序列號的實體
#[derive(Component, Debug, Clone)]
pub struct NetworkSerial {
    /// 網絡序列號
    pub serial: u32,
    /// 是否為永久性實體（不會被自動清理）
    pub persistent: bool,
}

impl NetworkSerial {
    /// 創建新的網絡序列號組件
    pub fn new(serial: u32) -> Self {
        Self {
            serial,
            persistent: false,
        }
    }

    /// 創建永久性網絡序列號組件
    pub fn persistent(serial: u32) -> Self {
        Self {
            serial,
            persistent: true,
        }
    }
}

/// 實體映射系統，自動為新實體分配序列號
#[allow(clippy::type_complexity)]
pub fn entity_mapping_system(
    mut commands: Commands,
    mut entity_mapping: ResMut<EntityMappingManager>,
    query: Query<
        (Entity, Option<&crate::core::ecs::components::Item>),
        (
            Without<NetworkSerial>,
            With<crate::core::ecs::components::NetworkSync>,
        ),
    >,
) {
    for (entity, item) in query.iter() {
        // 物品必須落在 Item 序列號區間，否則 ClassicUO 會當成 Mobile 而無法顯示
        let serial = if item.is_some() {
            entity_mapping.register_item(entity)
        } else {
            entity_mapping.register_entity(entity)
        };
        commands.entity(entity).insert(NetworkSerial::new(serial));
        debug!("為新實體 {:?} 分配序列號 {}", entity, serial);
    }
}

/// 實體清理系統，移除已銷毀實體的映射（作為兜底回收；上游已主動取消註冊者直接略過）
pub fn entity_cleanup_system(
    mut entity_mapping: ResMut<EntityMappingManager>,
    mut removed: RemovedComponents<NetworkSerial>,
    world: &World,
) {
    for entity in removed.read() {
        if !entity_mapping.has_entity(entity) {
            continue;
        }
        if let Some(serial) = entity_mapping.unregister_entity(entity) {
            debug!("移除已銷毀實體 {:?} 的映射 (序列號: {})", entity, serial);
        }
    }

    // 定期清理無效實體
    entity_mapping.cleanup_invalid_entities(world);
}

/// 初始化實體映射管理器系統
pub fn init_entity_mapping_system(mut commands: Commands) {
    commands.insert_resource(EntityMappingManager::new());
    info!("實體映射管理器已初始化");
}

/// 關閉實體映射管理器系統
pub fn shutdown_entity_mapping_system(mut entity_mapping: ResMut<EntityMappingManager>) {
    let count = entity_mapping.entity_count();
    info!("關閉實體映射管理器，共 {} 個實體映射", count);

    // 清理所有映射
    entity_mapping.serial_to_entity.clear();
    entity_mapping.entity_to_serial.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::world::World;

    #[test]
    fn test_entity_mapping_basic() {
        let mut world = World::new();
        let mut entity_mapping = EntityMappingManager::new();

        // 創建測試實體
        let entity1 = world.spawn_empty().id();
        let entity2 = world.spawn_empty().id();

        // 註冊實體
        let serial1 = entity_mapping.register_entity(entity1);
        let serial2 = entity_mapping.register_entity(entity2);

        assert_ne!(serial1, serial2, "序列號應該不同");
        assert!(serial1 >= 1, "序列號應該從1開始");
        assert!(serial2 >= 1, "序列號應該從1開始");

        // 測試獲取映射
        assert_eq!(entity_mapping.get_entity(serial1), Some(entity1));
        assert_eq!(entity_mapping.get_entity(serial2), Some(entity2));
        assert_eq!(entity_mapping.get_serial(entity1), Some(serial1));
        assert_eq!(entity_mapping.get_serial(entity2), Some(serial2));

        // 測試取消註冊
        assert_eq!(entity_mapping.unregister_entity(entity1), Some(serial1));
        assert_eq!(entity_mapping.get_entity(serial1), None);
        assert_eq!(entity_mapping.get_serial(entity1), None);
    }

    #[test]
    fn test_register_item_uses_item_serial_range() {
        let mut world = World::new();
        let mut entity_mapping = EntityMappingManager::new();

        let item_a = world.spawn_empty().id();
        let item_b = world.spawn_empty().id();
        let serial_a = entity_mapping.register_item(item_a);
        let serial_b = entity_mapping.register_item(item_b);
        let mobile_serial = entity_mapping.register_entity(world.spawn_empty().id());

        // ClassicUO `SerialHelper.IsItem`：0x4000_0000..0x8000_0000
        assert!((0x4000_0000..0x8000_0000).contains(&serial_a));
        assert!((0x4000_0000..0x8000_0000).contains(&serial_b));
        assert_ne!(serial_a, serial_b);
        // Mobile 仍須落在 0..0x4000_0000，否則客戶端會誤判為物品
        assert!((1..0x4000_0000).contains(&mobile_serial));
        assert_eq!(entity_mapping.get_serial(item_a), Some(serial_a));
    }

    #[test]
    fn test_entity_mapping_with_specified_serial() {
        let mut entity_mapping = EntityMappingManager::new();
        let entity = Entity::from_raw_u32(42).unwrap();

        // 使用指定序列號註冊
        assert!(entity_mapping.register_entity_with_serial(entity, 1000));
        assert_eq!(entity_mapping.get_entity(1000), Some(entity));
        assert_eq!(entity_mapping.get_serial(entity), Some(1000));

        // 嘗試重複註冊應該失敗
        let entity2 = Entity::from_raw_u32(43).unwrap();
        assert!(!entity_mapping.register_entity_with_serial(entity2, 1000));
        assert!(!entity_mapping.register_entity_with_serial(entity, 2000));
    }

    #[test]
    fn test_entity_mapping_cleanup() {
        let mut world = World::new();
        let mut entity_mapping = EntityMappingManager::new();

        // 創建並註冊實體
        let entity = world.spawn_empty().id();
        let serial = entity_mapping.register_entity(entity);

        // 銷毀實體
        world.despawn(entity);

        // 清理無效實體
        let removed = entity_mapping.cleanup_invalid_entities(&world);
        assert_eq!(removed, 1);
        assert_eq!(entity_mapping.get_entity(serial), None);
    }

    #[test]
    fn test_allocate_serial_skips_explicitly_reserved_serials() {
        let mut world = World::new();
        let mut entity_mapping = EntityMappingManager::new();
        let reserved = Entity::from_raw_u32(7).unwrap();
        // 先以指定序列號（例如玩家）占用游標起點
        assert!(entity_mapping.register_entity_with_serial(
            reserved,
            DYNAMIC_MOBILE_SERIAL_START
        ));

        let other = world.spawn_empty().id();
        let serial = entity_mapping.register_entity(other);
        assert_ne!(serial, DYNAMIC_MOBILE_SERIAL_START);
        assert_eq!(entity_mapping.get_entity(serial), Some(other));
    }

    #[test]
    fn test_advance_item_serial_past_avoids_reusing_restored_serial() {
        let mut world = World::new();
        let mut entity_mapping = EntityMappingManager::new();
        let restored = Entity::from_raw_u32(9).unwrap();
        let serial = ITEM_SERIAL_START + 2;
        assert!(entity_mapping.register_entity_with_serial(restored, serial));

        // 游標已推進至還原序列號之後，後續分配不得重撞既有號碼
        let fresh = entity_mapping.register_item(world.spawn_empty().id());
        assert_ne!(fresh, serial);
        assert!(fresh > serial);
        assert_eq!(entity_mapping.get_entity(serial), Some(restored));
    }

    #[test]
    fn test_entity_mapping_serial_allocation() {
        let entity_mapping = EntityMappingManager::new().with_max_serial(5);

        // 測試序列號分配循環
        let mut serials = Vec::new();
        for _ in 0..10 {
            serials.push(entity_mapping.allocate_serial());
        }

        // 檢查序列號在1-5之間循環
        assert!(serials.iter().all(|&s| s >= 1 && s <= 5));

        // 檢查序列號分布
        let unique_serials: std::collections::HashSet<_> = serials.iter().copied().collect();
        assert!(unique_serials.len() <= 5);
    }
}
