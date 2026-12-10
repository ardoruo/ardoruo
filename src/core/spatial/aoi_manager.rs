//! 興趣區域管理器
//!
//! 管理玩家的興趣區域（Area of Interest），動態更新玩家的可見實體。
//! 優化網路同步，只同步可見實體，減少不必要的網路流量。

use super::spatial_hash_grid::SpatialHashGrid;
use bevy_ecs::prelude::Entity;
use std::collections::{HashMap, HashSet};

/// 玩家興趣區域信息
#[derive(Debug, Clone)]
struct PlayerAOI {
    /// 玩家位置 (x, y)
    position: (f32, f32),
    /// 視野半徑
    view_range: f32,
    /// 最後更新時間戳（用於檢測變化）
    last_update: u64,
    /// 當前可見的實體集合
    visible_entities: HashSet<Entity>,
}

impl PlayerAOI {
    fn new(position: (f32, f32), view_range: f32) -> Self {
        Self {
            position,
            view_range,
            last_update: 0,
            visible_entities: HashSet::new(),
        }
    }

    /// 檢查位置是否發生顯著變化
    fn position_changed(&self, new_position: (f32, f32), threshold: f32) -> bool {
        let (old_x, old_y) = self.position;
        let (new_x, new_y) = new_position;
        let dx = new_x - old_x;
        let dy = new_y - old_y;
        dx * dx + dy * dy > threshold * threshold
    }
}

/// 興趣區域管理器
///
/// 管理所有玩家的興趣區域，動態更新可見實體集合。
/// 提供高效的實體可見性查詢和更新。
#[derive(Debug)]
pub struct AOIManager {
    /// 空間哈希網格，用於快速空間查詢
    grid: SpatialHashGrid,
    /// 玩家興趣區域信息
    players: HashMap<Entity, PlayerAOI>,
    /// 實體可見性映射：實體 -> 能看到該實體的玩家集合
    entity_visibility: HashMap<Entity, HashSet<Entity>>,
    /// 更新計數器
    update_counter: u64,
    /// 位置變化閾值（單位：遊戲世界單位）
    position_change_threshold: f32,
}

impl AOIManager {
    /// 創建新的興趣區域管理器
    ///
    /// # 參數
    /// - `cell_size`: 空間哈希網格的單元大小
    ///
    /// # 示例
    /// ```rust
    /// use ardor_uo::core::spatial::AOIManager;
    ///
    /// let aoi = AOIManager::new(10.0);
    /// ```
    pub fn new(cell_size: f32) -> Self {
        Self {
            grid: SpatialHashGrid::new(cell_size),
            players: HashMap::new(),
            entity_visibility: HashMap::new(),
            update_counter: 0,
            position_change_threshold: cell_size * 0.5, // 半個網格單元
        }
    }

    /// 添加玩家到興趣區域管理
    ///
    /// # 參數
    /// - `player_id`: 玩家實體 ID
    /// - `position`: 玩家位置 (x, y)
    /// - `view_range`: 視野半徑
    pub fn add_player(&mut self, player_id: Entity, position: (f32, f32), view_range: f32) {
        let player_aoi = PlayerAOI::new(position, view_range);
        self.players.insert(player_id, player_aoi);
        self.update_player_aoi(player_id);
    }

    /// 更新玩家位置
    ///
    /// # 參數
    /// - `player_id`: 玩家實體 ID
    /// - `new_position`: 新位置 (x, y)
    ///
    /// # 返回
    /// 如果玩家存在且位置發生顯著變化，返回 true
    pub fn update_player_position(&mut self, player_id: Entity, new_position: (f32, f32)) -> bool {
        if let Some(player_aoi) = self.players.get_mut(&player_id) {
            // 檢查位置是否發生顯著變化
            if player_aoi.position_changed(new_position, self.position_change_threshold) {
                player_aoi.position = new_position;
                self.update_player_aoi(player_id);
                true
            } else {
                false
            }
        } else {
            false
        }
    }

    /// 從興趣區域管理中移除玩家
    ///
    /// # 參數
    /// - `player_id`: 玩家實體 ID
    ///
    /// # 返回
    /// 如果玩家存在並被移除，返回 true
    pub fn remove_player(&mut self, player_id: Entity) -> bool {
        if let Some(player_aoi) = self.players.remove(&player_id) {
            // 從所有實體的可見性映射中移除該玩家
            for entity in player_aoi.visible_entities {
                if let Some(players) = self.entity_visibility.get_mut(&entity) {
                    players.remove(&player_id);
                    if players.is_empty() {
                        self.entity_visibility.remove(&entity);
                    }
                }
            }
            true
        } else {
            false
        }
    }

    /// 添加實體到空間管理
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    /// - `position`: 實體位置 (x, y)
    pub fn add_entity(&mut self, entity: Entity, position: (f32, f32)) {
        self.grid.insert(entity, position);
        self.update_entity_visibility(entity);
    }

    /// 更新實體位置
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    /// - `new_position`: 新位置 (x, y)
    ///
    /// # 返回
    /// 如果實體存在且位置發生變化，返回 true
    pub fn update_entity_position(&mut self, entity: Entity, new_position: (f32, f32)) -> bool {
        if self.grid.update(entity, new_position) {
            self.update_entity_visibility(entity);
            true
        } else {
            false
        }
    }

    /// 從空間管理中移除實體
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    ///
    /// # 返回
    /// 如果實體存在並被移除，返回 true
    pub fn remove_entity(&mut self, entity: Entity) -> bool {
        if self.grid.remove(entity) {
            // 從所有玩家的可見集合中移除該實體
            if let Some(players) = self.entity_visibility.remove(&entity) {
                for player_id in players {
                    if let Some(player_aoi) = self.players.get_mut(&player_id) {
                        player_aoi.visible_entities.remove(&entity);
                    }
                }
            }
            true
        } else {
            false
        }
    }

    /// 獲取玩家可見的實體集合
    ///
    /// # 參數
    /// - `player_id`: 玩家實體 ID
    ///
    /// # 返回
    /// 可見實體集合，如果玩家不存在則返回空集合
    pub fn get_visible_entities(&self, player_id: Entity) -> Vec<Entity> {
        self.players
            .get(&player_id)
            .map(|player_aoi| player_aoi.visible_entities.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 獲取能看到指定實體的玩家集合
    ///
    /// # 參數
    /// - `entity_id`: 實體 ID
    ///
    /// # 返回
    /// 能看到該實體的玩家集合
    pub fn get_players_seeing_entity(&self, entity_id: Entity) -> Vec<Entity> {
        self.entity_visibility
            .get(&entity_id)
            .map(|players| players.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 更新所有玩家的興趣區域
    ///
    /// 遍歷所有玩家，更新他們的可見實體集合。
    pub fn update_all_players(&mut self) {
        self.update_counter += 1;

        for player_id in self.players.keys().copied().collect::<Vec<_>>() {
            self.update_player_aoi(player_id);
        }
    }

    /// 更新指定玩家的興趣區域
    ///
    /// # 參數
    /// - `player_id`: 玩家實體 ID
    fn update_player_aoi(&mut self, player_id: Entity) {
        if let Some(player_aoi) = self.players.get_mut(&player_id) {
            player_aoi.last_update = self.update_counter;

            // 查詢玩家視野範圍內的實體
            let visible_entities = self
                .grid
                .query_range(player_aoi.position, player_aoi.view_range);

            // 計算新增和移除的實體
            let new_visible_set: HashSet<Entity> = visible_entities.iter().copied().collect();
            let old_visible_set = &player_aoi.visible_entities;

            let added_entities: Vec<Entity> = new_visible_set
                .difference(old_visible_set)
                .copied()
                .collect();
            let removed_entities: Vec<Entity> = old_visible_set
                .difference(&new_visible_set)
                .copied()
                .collect();

            // 更新玩家可見集合
            player_aoi.visible_entities = new_visible_set;

            // 更新實體可見性映射
            for &entity in &added_entities {
                self.entity_visibility
                    .entry(entity)
                    .or_default()
                    .insert(player_id);
            }

            for &entity in &removed_entities {
                if let Some(players) = self.entity_visibility.get_mut(&entity) {
                    players.remove(&player_id);
                    if players.is_empty() {
                        self.entity_visibility.remove(&entity);
                    }
                }
            }
        }
    }

    /// 更新指定實體的可見性
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    fn update_entity_visibility(&mut self, entity: Entity) {
        if let Some(position) = self.grid.get_position(entity) {
            // 查找所有能看到該實體的玩家
            let mut players_seeing_entity = HashSet::new();

            for (&player_id, player_aoi) in &self.players {
                let dx = position.0 - player_aoi.position.0;
                let dy = position.1 - player_aoi.position.1;
                let distance_squared = dx * dx + dy * dy;

                if distance_squared <= player_aoi.view_range * player_aoi.view_range {
                    players_seeing_entity.insert(player_id);
                }
            }

            // 更新實體可見性映射
            if players_seeing_entity.is_empty() {
                self.entity_visibility.remove(&entity);
            } else {
                self.entity_visibility.insert(entity, players_seeing_entity);
            }

            // 更新相關玩家的可見集合
            for &player_id in self
                .entity_visibility
                .get(&entity)
                .unwrap_or(&HashSet::new())
            {
                if let Some(player_aoi) = self.players.get_mut(&player_id) {
                    player_aoi.visible_entities.insert(entity);
                }
            }
        }
    }

    /// 獲取玩家數量
    pub fn player_count(&self) -> usize {
        self.players.len()
    }

    /// 獲取實體數量
    pub fn entity_count(&self) -> usize {
        self.grid.entity_count()
    }

    /// 獲取更新計數器值
    pub fn update_counter(&self) -> u64 {
        self.update_counter
    }

    /// 設置位置變化閾值
    pub fn set_position_change_threshold(&mut self, threshold: f32) {
        self.position_change_threshold = threshold;
    }

    /// 獲取位置變化閾值
    pub fn position_change_threshold(&self) -> f32 {
        self.position_change_threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::Entity;

    #[test]
    fn test_add_and_remove_player() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);

        aoi.add_player(player, (50.0, 50.0), 30.0);
        assert_eq!(aoi.player_count(), 1);

        assert!(aoi.remove_player(player));
        assert_eq!(aoi.player_count(), 0);
    }

    #[test]
    fn test_update_player_position() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);

        aoi.add_player(player, (50.0, 50.0), 30.0);

        // 小幅度移動，不應觸發更新
        assert!(!aoi.update_player_position(player, (51.0, 51.0)));

        // 大幅度移動，應觸發更新
        assert!(aoi.update_player_position(player, (70.0, 70.0)));
    }

    #[test]
    fn test_entity_visibility() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);
        let entity = Entity::from_bits(2);

        aoi.add_player(player, (50.0, 50.0), 30.0);
        aoi.add_entity(entity, (60.0, 60.0)); // 距離 ~14.14，在視野範圍內

        let visible = aoi.get_visible_entities(player);
        assert_eq!(visible.len(), 1);
        assert!(visible.contains(&entity));

        let players_seeing = aoi.get_players_seeing_entity(entity);
        assert_eq!(players_seeing.len(), 1);
        assert!(players_seeing.contains(&player));
    }

    #[test]
    fn test_entity_out_of_range() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);
        let entity = Entity::from_bits(2);

        aoi.add_player(player, (50.0, 50.0), 30.0);
        aoi.add_entity(entity, (100.0, 100.0)); // 距離 ~70.71，超出視野範圍

        let visible = aoi.get_visible_entities(player);
        assert_eq!(visible.len(), 0);
    }

    #[test]
    fn test_entity_movement() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);
        let entity = Entity::from_bits(2);

        aoi.add_player(player, (50.0, 50.0), 30.0);
        aoi.add_entity(entity, (100.0, 100.0)); // 初始位置超出視野

        let visible_before = aoi.get_visible_entities(player);
        assert_eq!(visible_before.len(), 0);

        // 移動實體到視野範圍內
        aoi.update_entity_position(entity, (60.0, 60.0));

        let visible_after = aoi.get_visible_entities(player);
        assert_eq!(visible_after.len(), 1);
        assert!(visible_after.contains(&entity));
    }

    #[test]
    fn test_remove_entity() {
        let mut aoi = AOIManager::new(10.0);
        let player = Entity::from_bits(1);
        let entity = Entity::from_bits(2);

        aoi.add_player(player, (50.0, 50.0), 30.0);
        aoi.add_entity(entity, (60.0, 60.0));

        let visible_before = aoi.get_visible_entities(player);
        assert_eq!(visible_before.len(), 1);

        assert!(aoi.remove_entity(entity));

        let visible_after = aoi.get_visible_entities(player);
        assert_eq!(visible_after.len(), 0);
    }

    #[test]
    fn test_update_all_players() {
        let mut aoi = AOIManager::new(10.0);
        let player1 = Entity::from_bits(1);
        let player2 = Entity::from_bits(2);
        let entity = Entity::from_bits(3);

        aoi.add_player(player1, (50.0, 50.0), 30.0);
        aoi.add_player(player2, (100.0, 100.0), 30.0);
        aoi.add_entity(entity, (60.0, 60.0)); // 靠近 player1

        let counter_before = aoi.update_counter();

        aoi.update_all_players();

        let counter_after = aoi.update_counter();
        assert_eq!(counter_after, counter_before + 1);

        let visible1 = aoi.get_visible_entities(player1);
        let visible2 = aoi.get_visible_entities(player2);

        assert_eq!(visible1.len(), 1);
        assert_eq!(visible2.len(), 0);
    }
}
