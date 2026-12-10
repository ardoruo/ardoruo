//! 腳本橋接系統
//!
//! 提供 Rhai 腳本引擎與 ECS 世界的橋接，支持熱重載和動態腳本執行。

pub mod api;
pub mod api_batch_optimizer;
pub mod context;
pub mod event_integrator;
pub mod event_optimizer;
pub mod performance_monitor;
pub mod script_cache;
pub mod script_debugger;
pub mod script_engine;
pub mod script_event_bridge;
pub mod script_registry;
pub mod script_security_manager;
pub mod script_subscription_manager;
pub mod script_watcher;
pub mod script_watcher_background;
// 重新導出主要類型
pub use event_integrator::EventIntegrator;
pub use script_engine::ScriptEngine;
pub use script_event_bridge::ScriptEventBridge;
pub use script_registry::{
    ScriptCategory, ScriptMetadata, ScriptPathError, ScriptRegistry, ScriptRegistryError,
    ScriptScanReport, ScriptStatus,
};
