//! 空間索引系統
//!
//! 提供高效的空間查詢和興趣區域管理功能。
//!
//! ## 主要組件
//! - `SpatialHashGrid`: 空間哈希網格，提供 O(1) 複雜度的空間查詢
//! - `AOIManager`: 興趣區域管理器，管理玩家的可見實體
//! - `SpatialQuery`: 空間查詢接口，支持範圍查詢和最近鄰查詢
//!
//! ## 使用示例
//! ```rust
//! use ardor_uo::core::spatial::{SpatialHashGrid, AOIManager};
//! use bevy_ecs::prelude::Entity;
//!
//! let mut grid = SpatialHashGrid::new(10.0);
//! let entity = Entity::from_bits(1);
//! grid.insert(entity, (100.0, 200.0));
//!
//! let mut aoi = AOIManager::new(10.0);
//! aoi.add_player(entity, (100.0, 200.0), 50.0);
//! ```

pub mod aoi_manager;
pub mod query;
pub mod spatial_hash_grid;
pub mod system;

// 重新導出常用類型
pub use aoi_manager::AOIManager;
pub use spatial_hash_grid::SpatialHashGrid;

#[cfg(test)]
mod tests;
