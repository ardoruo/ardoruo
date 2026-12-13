//! GM 進階指令服務（`GM-20` ~ `GM-26`）。
//!
//! - [`inspect`]：`[props`／`[set`／`[viewpack`／`[viewbank`
//! - [`help_page`]：`[pages`／`[pagego` 與 Web 後台共用求助單服務
//! - [`world_service`]：GM 指令與 Web 管理後台共用的世界動作與稽核服務

pub mod help_page;
pub mod inspect;
pub mod test_commands;
pub mod world_service;
