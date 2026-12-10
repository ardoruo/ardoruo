//! ECS (Entity-Component-System) 核心模組
//!
//! 提供 ArdorUO 伺服器的實體組件系統實現，用於管理遊戲世界中的實體、組件和系統。

pub mod components;
pub mod events;
pub mod scheduler;
pub mod systems;
pub mod world;

#[cfg(test)]
mod tests;

// 重新導出常用類型
