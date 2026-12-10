//! 持久化資源管理系統
//!
//! 提供持久化相關的資源管理，包括配置、狀態跟踪和性能指標。

use bevy_ecs::prelude::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

use crate::persistence::EntityStore;
use crate::persistence::incremental_save::IncrementalSaveManager;

/// 持久化資源配置
#[derive(Resource, Debug, Clone)]
pub struct PersistenceResourcesConfig {
    /// 是否啟用持久化
    pub enabled: bool,
    /// 持久化模式
    pub persistence_mode: PersistenceMode,
    /// 自動保存間隔（秒）
    pub auto_save_interval: Duration,
    /// 最大實體緩存大小
    pub max_entity_cache_size: usize,
    /// 是否啟用性能監控
    pub performance_monitoring_enabled: bool,
    /// 性能監控採樣間隔（秒）
    pub performance_sampling_interval: Duration,
}

/// 持久化模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceMode {
    /// 全量持久化（傳統模式）
    Full,
    /// 增量持久化（高性能模式）
    Incremental,
    /// 混合模式（根據實體類型選擇）
    Hybrid,
    /// 僅內存模式（測試用）
    MemoryOnly,
}

impl Default for PersistenceResourcesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            persistence_mode: PersistenceMode::Incremental,
            auto_save_interval: Duration::from_secs(300), // 5分鐘
            max_entity_cache_size: 10000,
            performance_monitoring_enabled: true,
            performance_sampling_interval: Duration::from_secs(60),
        }
    }
}

/// 持久化資源狀態
#[derive(Resource, Debug, Clone)]
pub struct PersistenceResourcesState {
    /// 當前狀態
    pub current_state: PersistenceState,
    /// 上次狀態變更時間
    pub last_state_change: Instant,
    /// 實體緩存大小
    pub entity_cache_size: usize,
    /// 是否正在保存
    pub is_saving: bool,
    /// 是否正在加載
    pub is_loading: bool,
    /// 最後保存時間
    pub last_save_time: Option<Instant>,
    /// 最後加載時間
    pub last_load_time: Option<Instant>,
    /// 錯誤計數
    pub error_count: u64,
    /// 警告計數
    pub warning_count: u64,
}

/// 持久化狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceState {
    /// 未初始化
    Uninitialized,
    /// 正在初始化
    Initializing,
    /// 就緒（運行中）
    Ready,
    /// 正在保存
    Saving,
    /// 正在加載
    Loading,
    /// 錯誤狀態
    Error,
    /// 正在關閉
    ShuttingDown,
    /// 已關閉
    Shutdown,
}

impl Default for PersistenceResourcesState {
    fn default() -> Self {
        Self {
            current_state: PersistenceState::Uninitialized,
            last_state_change: Instant::now(),
            entity_cache_size: 0,
            is_saving: false,
            is_loading: false,
            last_save_time: None,
            last_load_time: None,
            error_count: 0,
            warning_count: 0,
        }
    }
}

impl PersistenceResourcesState {
    /// 變更狀態
    pub fn change_state(&mut self, new_state: PersistenceState) {
        let old_state = self.current_state;
        self.current_state = new_state;
        self.last_state_change = Instant::now();

        debug!("持久化資源狀態變更: {:?} -> {:?}", old_state, new_state);
    }

    /// 檢查是否處於就緒狀態
    pub fn is_ready(&self) -> bool {
        matches!(self.current_state, PersistenceState::Ready)
    }

    /// 檢查是否處於錯誤狀態
    pub fn is_error(&self) -> bool {
        matches!(self.current_state, PersistenceState::Error)
    }

    /// 記錄錯誤並重設進行中旗標，避免後續作業永久卡死
    pub fn record_error(&mut self) {
        self.error_count += 1;
        self.is_saving = false;
        self.is_loading = false;
        self.change_state(PersistenceState::Error);
    }

    /// 記錄警告
    pub fn record_warning(&mut self) {
        self.warning_count += 1;
    }

    /// 開始保存操作
    pub fn start_saving(&mut self) {
        self.is_saving = true;
        self.current_state = PersistenceState::Saving;
    }

    /// 結束保存操作
    pub fn finish_saving(&mut self) {
        self.is_saving = false;
        self.last_save_time = Some(Instant::now());
        self.current_state = PersistenceState::Ready;
    }

    /// 開始加載操作
    pub fn start_loading(&mut self) {
        self.is_loading = true;
        self.current_state = PersistenceState::Loading;
    }

    /// 結束加載操作
    pub fn finish_loading(&mut self) {
        self.is_loading = false;
        self.last_load_time = Some(Instant::now());
        self.current_state = PersistenceState::Ready;
    }

    /// 獲取狀態摘要
    pub fn get_summary(&self) -> String {
        format!(
            "狀態: {:?}, 緩存: {}實體, 錯誤: {}, 警告: {}",
            self.current_state, self.entity_cache_size, self.error_count, self.warning_count
        )
    }
}

/// 持久化性能指標
#[derive(Resource, Debug, Clone)]
pub struct PersistenceMetrics {
    /// 總保存次數
    pub total_saves: u64,
    /// 總加載次數
    pub total_loads: u64,
    /// 總保存實體數
    pub total_saved_entities: u64,
    /// 總加載實體數
    pub total_loaded_entities: u64,
    /// 平均保存時間（毫秒）
    pub avg_save_time_ms: f64,
    /// 平均加載時間（毫秒）
    pub avg_load_time_ms: f64,
    /// 最後採樣時間
    pub last_sample_time: Instant,
}

impl Default for PersistenceMetrics {
    fn default() -> Self {
        Self {
            total_saves: 0,
            total_loads: 0,
            total_saved_entities: 0,
            total_loaded_entities: 0,
            avg_save_time_ms: 0.0,
            avg_load_time_ms: 0.0,
            last_sample_time: Instant::now(),
        }
    }
}

impl PersistenceMetrics {
    /// 記錄保存操作
    pub fn record_save(&mut self, entity_count: usize, duration: Duration) {
        self.total_saves += 1;
        self.total_saved_entities += entity_count as u64;

        let duration_ms = duration.as_millis() as f64;

        // 更新平均時間
        if self.total_saves == 1 {
            self.avg_save_time_ms = duration_ms;
        } else {
            self.avg_save_time_ms = (self.avg_save_time_ms * (self.total_saves - 1) as f64
                + duration_ms)
                / self.total_saves as f64;
        }

        self.last_sample_time = Instant::now();
    }

    /// 記錄加載操作
    pub fn record_load(&mut self, entity_count: usize, duration: Duration) {
        self.total_loads += 1;
        self.total_loaded_entities += entity_count as u64;

        let duration_ms = duration.as_millis() as f64;

        // 更新平均時間
        if self.total_loads == 1 {
            self.avg_load_time_ms = duration_ms;
        } else {
            self.avg_load_time_ms = (self.avg_load_time_ms * (self.total_loads - 1) as f64
                + duration_ms)
                / self.total_loads as f64;
        }

        self.last_sample_time = Instant::now();
    }

    /// 獲取性能指標摘要
    pub fn get_summary(&self) -> String {
        format!(
            "保存: {}次 ({}實體, 平均{:.2}ms), 加載: {}次 ({}實體, 平均{:.2}ms)",
            self.total_saves,
            self.total_saved_entities,
            self.avg_save_time_ms,
            self.total_loads,
            self.total_loaded_entities,
            self.avg_load_time_ms
        )
    }
}

/// 持久化資源管理器
#[derive(Resource, Debug, Clone)]
pub struct PersistenceResources {
    /// 配置
    pub config: PersistenceResourcesConfig,
    /// 狀態
    pub state: PersistenceResourcesState,
    /// 性能指標
    pub metrics: PersistenceMetrics,
    /// 實體儲存抽象介面（可選）
    pub entity_repository: Option<Arc<dyn EntityStore>>,
    /// 增量保存管理器（可選）
    pub save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    /// 最後自動保存時間
    pub last_auto_save: Instant,
    /// 最後性能採樣時間
    pub last_performance_sample: Instant,
}

impl Default for PersistenceResources {
    fn default() -> Self {
        Self {
            config: PersistenceResourcesConfig::default(),
            state: PersistenceResourcesState::default(),
            metrics: PersistenceMetrics::default(),
            entity_repository: None,
            save_manager: None,
            last_auto_save: Instant::now(),
            last_performance_sample: Instant::now(),
        }
    }
}

impl PersistenceResources {
    /// 創建新的持久化資源管理器
    pub fn new(
        config: PersistenceResourcesConfig,
        entity_repository: Option<Arc<dyn EntityStore>>,
        save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    ) -> Self {
        let mut resources = Self {
            config,
            state: PersistenceResourcesState::default(),
            metrics: PersistenceMetrics::default(),
            entity_repository,
            save_manager,
            last_auto_save: Instant::now(),
            last_performance_sample: Instant::now(),
        };

        resources.state.change_state(PersistenceState::Initializing);

        info!("持久化資源管理器已創建");
        resources
    }

    /// 設置實體倉庫
    pub fn set_entity_repository(&mut self, repository: Arc<dyn EntityStore>) {
        self.entity_repository = Some(repository);
        info!("持久化資源：已設置實體倉庫");
    }

    /// 設置增量保存管理器
    pub fn set_save_manager(&mut self, manager: Arc<Mutex<IncrementalSaveManager>>) {
        self.save_manager = Some(manager);
        info!("持久化資源：已設置增量保存管理器");
    }

    /// 初始化持久化資源
    pub fn initialize(&mut self) -> bool {
        if !self.config.enabled {
            info!("持久化資源：持久化已禁用，跳過初始化");
            self.state.change_state(PersistenceState::Ready);
            return true;
        }

        self.state.change_state(PersistenceState::Initializing);

        // 檢查必要資源
        if self.entity_repository.is_none()
            && self.config.persistence_mode != PersistenceMode::MemoryOnly
        {
            self.state.record_error();
            error!("持久化資源：未設置實體倉庫，但持久化模式不是 MemoryOnly");
            return false;
        }

        // 根據模式進行初始化
        match self.config.persistence_mode {
            PersistenceMode::Full => {
                info!("持久化資源：初始化全量持久化模式");
            }
            PersistenceMode::Incremental => {
                info!("持久化資源：初始化增量持久化模式");
                if self.save_manager.is_none() {
                    warn!("持久化資源：增量持久化模式但未設置保存管理器");
                }
            }
            PersistenceMode::Hybrid => {
                info!("持久化資源：初始化混合持久化模式");
            }
            PersistenceMode::MemoryOnly => {
                info!("持久化資源：初始化僅內存模式（測試用）");
            }
        }

        self.state.change_state(PersistenceState::Ready);
        info!("持久化資源：初始化完成，狀態就緒");

        true
    }

    /// 檢查是否需要自動保存
    pub fn should_auto_save(&self) -> bool {
        self.config.enabled
            && !self.state.is_saving
            && !self.state.is_loading
            && self.state.is_ready()
            && self.last_auto_save.elapsed() >= self.config.auto_save_interval
    }

    /// 執行自動保存
    pub fn perform_auto_save(&mut self) -> bool {
        if !self.should_auto_save() {
            return false;
        }

        info!("持久化資源：執行自動保存");
        self.state.start_saving();
        self.last_auto_save = Instant::now();

        true
    }

    /// 完成自動保存
    pub fn finish_auto_save(&mut self, success: bool) {
        if success {
            info!("持久化資源：自動保存完成");
            self.state.finish_saving();
        } else {
            error!("持久化資源：自動保存失敗");
            self.state.record_error();
        }
    }

    /// 採樣性能指標
    pub fn sample_performance_metrics(&mut self) {
        if !self.config.performance_monitoring_enabled {
            return;
        }

        let now = Instant::now();
        if now.duration_since(self.last_performance_sample)
            >= self.config.performance_sampling_interval
        {
            info!("持久化資源性能指標: {}", self.metrics.get_summary());
            info!("持久化資源狀態: {}", self.state.get_summary());

            self.last_performance_sample = now;
        }
    }

    /// 獲取資源摘要
    pub fn get_resources_summary(&self) -> String {
        format!(
            "配置: {:?}模式, 狀態: {}, 指標: {}",
            self.config.persistence_mode,
            self.state.get_summary(),
            self.metrics.get_summary()
        )
    }

    /// 關閉持久化資源
    pub fn shutdown(&mut self) {
        info!("持久化資源：正在關閉...");
        self.state.change_state(PersistenceState::ShuttingDown);

        // 執行最終保存（如果啟用）
        if self.config.enabled && self.state.is_ready() {
            self.perform_auto_save();
        }

        self.state.change_state(PersistenceState::Shutdown);
        info!("持久化資源：已關閉");
    }
}

/// 持久化資源更新系統
pub fn persistence_resources_update_system(mut resources: ResMut<PersistenceResources>) {
    // 檢查並執行自動保存
    if resources.perform_auto_save() {
        debug!("持久化資源：自動保存已觸發");
    }

    // 採樣性能指標
    resources.sample_performance_metrics();
}

/// 持久化資源監控系統
pub fn persistence_resources_monitoring_system(resources: Res<PersistenceResources>) {
    // 定期記錄資源狀態（每60秒）
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROCESS_START: OnceLock<Instant> = OnceLock::new();
    static LAST_LOG_MS: AtomicU64 = AtomicU64::new(u64::MAX);

    let start = *PROCESS_START.get_or_init(Instant::now);
    let now_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let last_ms = LAST_LOG_MS.load(Ordering::Relaxed);
    let should_log = last_ms == u64::MAX || now_ms.saturating_sub(last_ms) >= 60_000;

    if should_log {
        if resources.config.performance_monitoring_enabled {
            debug!("持久化資源監控: {}", resources.get_resources_summary());
        }
        LAST_LOG_MS.store(now_ms, Ordering::Relaxed);
    }

    // 檢查錯誤狀態
    if resources.state.is_error() {
        warn!("持久化資源處於錯誤狀態");
    }
}

/// 初始化持久化資源系統
pub fn init_persistence_resources_system(
    mut commands: Commands,
    config: Option<PersistenceResourcesConfig>,
    entity_repository: Option<Arc<dyn EntityStore>>,
    save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
) {
    let config = config.unwrap_or_default();
    let mut resources = PersistenceResources::new(config, entity_repository, save_manager);

    commands.insert_resource(resources.config.clone());
    commands.insert_resource(resources.state.clone());
    commands.insert_resource(resources.metrics.clone());
    commands.insert_resource(resources.clone());

    // 初始化資源
    if resources.initialize() {
        info!("持久化資源系統：已初始化");
    } else {
        error!("持久化資源系統：初始化失敗");
    }
}

/// 清理持久化資源系統
pub fn cleanup_persistence_resources_system(
    mut commands: Commands,
    resources: Option<ResMut<PersistenceResources>>,
) {
    if let Some(mut resources) = resources {
        resources.shutdown();
    }

    commands.remove_resource::<PersistenceResources>();
    commands.remove_resource::<PersistenceResourcesConfig>();
    commands.remove_resource::<PersistenceResourcesState>();
    commands.remove_resource::<PersistenceMetrics>();

    info!("持久化資源系統：已清理");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_persistence_resources_config_default() {
        let config = PersistenceResourcesConfig::default();
        assert!(config.enabled);
        assert_eq!(config.persistence_mode, PersistenceMode::Incremental);
        assert_eq!(config.auto_save_interval, Duration::from_secs(300));
        assert_eq!(config.max_entity_cache_size, 10000);
        assert!(config.performance_monitoring_enabled);
        assert_eq!(
            config.performance_sampling_interval,
            Duration::from_secs(60)
        );
    }

    #[test]
    fn test_persistence_resources_state_default() {
        let state = PersistenceResourcesState::default();
        assert_eq!(state.current_state, PersistenceState::Uninitialized);
        assert_eq!(state.entity_cache_size, 0);
        assert!(!state.is_saving);
        assert!(!state.is_loading);
        assert_eq!(state.error_count, 0);
        assert_eq!(state.warning_count, 0);
    }

    #[test]
    fn test_persistence_resources_state_change() {
        let mut state = PersistenceResourcesState::default();
        assert_eq!(state.current_state, PersistenceState::Uninitialized);

        state.change_state(PersistenceState::Ready);
        assert_eq!(state.current_state, PersistenceState::Ready);
        assert!(state.last_state_change > Instant::now() - Duration::from_secs(1));
    }

    #[test]
    fn test_persistence_resources_state_ready_check() {
        let mut state = PersistenceResourcesState::default();
        assert!(!state.is_ready());

        state.change_state(PersistenceState::Ready);
        assert!(state.is_ready());

        state.change_state(PersistenceState::Error);
        assert!(!state.is_ready());
        assert!(state.is_error());
    }

    #[test]
    fn test_persistence_resources_state_error_recording() {
        let mut state = PersistenceResourcesState::default();
        assert_eq!(state.error_count, 0);

        state.record_error();
        assert_eq!(state.error_count, 1);
        assert!(state.is_error());
    }

    #[test]
    fn test_persistence_resources_state_warning_recording() {
        let mut state = PersistenceResourcesState::default();
        assert_eq!(state.warning_count, 0);

        state.record_warning();
        assert_eq!(state.warning_count, 1);
    }

    #[test]
    fn test_persistence_metrics_default() {
        let metrics = PersistenceMetrics::default();
        assert_eq!(metrics.total_saves, 0);
        assert_eq!(metrics.total_loads, 0);
        assert_eq!(metrics.total_saved_entities, 0);
        assert_eq!(metrics.total_loaded_entities, 0);
        assert_eq!(metrics.avg_save_time_ms, 0.0);
        assert_eq!(metrics.avg_load_time_ms, 0.0);
    }

    #[test]
    fn test_persistence_metrics_record_save() {
        let mut metrics = PersistenceMetrics::default();

        metrics.record_save(5, Duration::from_millis(100));
        assert_eq!(metrics.total_saves, 1);
        assert_eq!(metrics.total_saved_entities, 5);
        assert_eq!(metrics.avg_save_time_ms, 100.0);

        metrics.record_save(3, Duration::from_millis(200));
        assert_eq!(metrics.total_saves, 2);
        assert_eq!(metrics.total_saved_entities, 8);
        assert_eq!(metrics.avg_save_time_ms, 150.0); // (100 + 200) / 2
    }

    #[test]
    fn test_persistence_metrics_record_load() {
        let mut metrics = PersistenceMetrics::default();

        metrics.record_load(10, Duration::from_millis(50));
        assert_eq!(metrics.total_loads, 1);
        assert_eq!(metrics.total_loaded_entities, 10);
        assert_eq!(metrics.avg_load_time_ms, 50.0);

        metrics.record_load(7, Duration::from_millis(150));
        assert_eq!(metrics.total_loads, 2);
        assert_eq!(metrics.total_loaded_entities, 17);
        assert_eq!(metrics.avg_load_time_ms, 100.0); // (50 + 150) / 2
    }

    #[test]
    fn test_persistence_resources_new() {
        let config = PersistenceResourcesConfig::default();
        let resources = PersistenceResources::new(config, None, None);

        assert_eq!(
            resources.config.persistence_mode,
            PersistenceMode::Incremental
        );
        assert_eq!(
            resources.state.current_state,
            PersistenceState::Initializing
        );
        assert!(resources.entity_repository.is_none());
        assert!(resources.save_manager.is_none());
    }

    #[test]
    fn test_persistence_resources_initialize() {
        let mut config = PersistenceResourcesConfig::default();
        config.persistence_mode = PersistenceMode::MemoryOnly;
        let mut resources = PersistenceResources::new(config, None, None);

        let result = resources.initialize();
        assert!(result);
        assert_eq!(resources.state.current_state, PersistenceState::Ready);
    }

    #[test]
    fn test_persistence_resources_initialize_disabled() {
        let mut config = PersistenceResourcesConfig::default();
        config.enabled = false;
        let mut resources = PersistenceResources::new(config, None, None);

        let result = resources.initialize();
        assert!(result);
        assert_eq!(resources.state.current_state, PersistenceState::Ready);
    }

    #[test]
    fn test_persistence_resources_should_auto_save() {
        let config = PersistenceResourcesConfig::default();
        let mut resources = PersistenceResources::new(config, None, None);

        // 初始狀態不應該自動保存
        assert!(!resources.should_auto_save());

        // 設置為就緒狀態
        resources.state.change_state(PersistenceState::Ready);

        // 剛設置為就緒，不應該自動保存
        assert!(!resources.should_auto_save());

        // 模擬時間過去
        resources.last_auto_save = Instant::now() - Duration::from_secs(400);

        // 現在應該可以自動保存
        assert!(resources.should_auto_save());
    }

    #[test]
    fn test_persistence_resources_perform_auto_save() {
        let config = PersistenceResourcesConfig::default();
        let mut resources = PersistenceResources::new(config, None, None);

        // 初始狀態不應該執行自動保存
        assert!(!resources.perform_auto_save());

        // 設置為就緒狀態並模擬時間過去
        resources.state.change_state(PersistenceState::Ready);
        resources.last_auto_save = Instant::now() - Duration::from_secs(400);

        // 現在應該執行自動保存
        assert!(resources.perform_auto_save());
        assert!(resources.state.is_saving);
        assert_eq!(resources.state.current_state, PersistenceState::Saving);
    }

    #[test]
    fn test_persistence_resources_finish_auto_save() {
        let config = PersistenceResourcesConfig::default();
        let mut resources = PersistenceResources::new(config, None, None);
        resources.state.change_state(PersistenceState::Ready);

        // 開始保存
        resources.state.start_saving();

        // 完成保存（成功）
        resources.finish_auto_save(true);
        assert!(!resources.state.is_saving);
        assert_eq!(resources.state.current_state, PersistenceState::Ready);
        assert!(resources.state.last_save_time.is_some());

        // 開始保存
        resources.state.start_saving();

        // 完成保存（失敗）
        resources.finish_auto_save(false);
        assert!(!resources.state.is_saving);
        assert!(resources.state.is_error());
        assert_eq!(resources.state.error_count, 1);
    }

    #[test]
    fn test_persistence_resources_shutdown() {
        let config = PersistenceResourcesConfig::default();
        let mut resources = PersistenceResources::new(config, None, None);
        resources.state.change_state(PersistenceState::Ready);

        resources.shutdown();
        assert_eq!(resources.state.current_state, PersistenceState::Shutdown);
    }

    #[test]
    fn test_persistence_resources_state_record_error_clears_active_flags() {
        let mut state = PersistenceResourcesState::default();
        state.start_saving();
        assert!(state.is_saving);
        state.record_error();
        assert!(!state.is_saving);
        assert!(!state.is_loading);
        assert!(state.is_error());
        assert_eq!(state.error_count, 1);

        state.start_loading();
        assert!(state.is_loading);
        state.record_error();
        assert!(!state.is_saving);
        assert!(!state.is_loading);
        assert!(state.is_error());
        assert_eq!(state.error_count, 2);
    }

    #[test]
    fn test_persistence_resources_auto_save_recovers_after_failure() {
        let config = PersistenceResourcesConfig::default();
        let mut resources = PersistenceResources::new(config, None, None);
        resources.state.change_state(PersistenceState::Ready);
        resources.last_auto_save = Instant::now() - Duration::from_secs(400);

        assert!(resources.perform_auto_save());
        assert!(resources.state.is_saving);

        resources.finish_auto_save(false);
        assert!(!resources.state.is_saving);
        assert!(resources.state.is_error());
        assert_eq!(resources.state.error_count, 1);

        // 系統恢復 Ready 且經過存檔間隔後，應可再次觸發自動保存，不應永久卡死
        resources.state.change_state(PersistenceState::Ready);
        resources.last_auto_save = Instant::now() - Duration::from_secs(400);
        assert!(resources.should_auto_save());
        assert!(resources.perform_auto_save());
        assert!(resources.state.is_saving);
    }
}
