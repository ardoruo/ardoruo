//! 雙模型開關、狀態與按需下載的共享執行期 Handle（`AI-06b`）。
//!
//! HTTP Handler 與 GM 指令只透過本模組讀寫「共享狀態快照 + 有界命令通道」，
//! 不持有、也不鎖定 Bevy ECS `World`：
//! - 開關／狀態：[`RuntimeModelStatus`] 由 `Arc<Mutex<..>>` 共享，讀寫皆為同步記憶體操作；
//! - 持久化：呼叫端以 [`crate::persistence::SqliteAiStore`] 的非同步介面落盤；
//! - 下載：命令經有界 `mpsc::Sender` 投遞，由專屬背景工作（`spawn_blocking`）
//!   循序處理，重複觸發以 [`AiModelRuntime::try_begin_download`] 標記防呆，
//!   不啟動第二次下載；
//! - LightGBM 熱載入：沿用 [`LightGbmRuntime::reload_in_background`] 的專屬執行緒。
//!
//! `[待確認規格]`：
//! - 模型 Manifest URL、版本命名與 SHA-256 來源尚未定案，故下載命令只承載
//!   「模型種類 + 來源標記」，實際抓取內容由後續下載工作決定。
//! - LLM 端點的健康檢查（HTTP 探測）尚未定案，就緒與否僅取決於已落盤的
//!   [`LocalModelState`]。
//! - LightGBM 熱重載 wait 上限固定為 [`LIGHTGBM_RELOAD_WAIT`]。

// 本模組為 Web／GM／ECS 共用的公開擴充點，部分介面僅由後續任務或測試使用。
#![allow(dead_code)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use bevy_ecs::prelude::Resource;

use crate::core::ecs::systems::ai_circuit_breaker::AiCircuitBreaker;
use crate::core::ecs::systems::ai_lightgbm::LightGbmRuntime;
use crate::core::ecs::systems::ai_model::{
    DualModelToggles, LocalModelState, ModelKind, ModelStateError, RuntimeModelStatus,
};

/// 下載命令有界佇列容量。
pub const MODEL_DOWNLOAD_COMMAND_CAPACITY: usize = 8;
/// LightGBM 背景熱載入等待上限。
pub const LIGHTGBM_RELOAD_WAIT: Duration = Duration::from_secs(30);

/// 背景工作進度回報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelTaskEvent {
    /// 狀態已變更並完成持久化。
    Persisted {
        /// 模型種類
        kind: ModelKind,
        /// 持久化後的狀態
        state: LocalModelState,
    },
    /// 工作失敗（狀態保留原值或標記為損壞，交由呼叫端決定）。
    Failed {
        /// 模型種類
        kind: ModelKind,
        /// 失敗原因
        reason: String,
    },
}

/// LightGBM 熱載入結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LightGbmReloadOutcome {
    /// 新模型已原子替換
    Loaded {
        /// 模型世代
        generation: u64,
        /// 特徵維度
        feature_count: usize,
        /// 輸出類別數
        class_count: usize,
        /// 模型路徑
        path: PathBuf,
    },
    /// 同世代已有請求在途，本次忽略
    AlreadyInFlight,
    /// 載入失敗（保留舊模型）
    Failed {
        /// 失敗原因
        reason: String,
    },
}

/// 按需下載／熱載入請求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelTaskRequest {
    /// 依既有 artifact 設定載入 LightGBM 原生 `.txt` 模型。
    ReloadLightGbm {
        /// 模型檔路徑
        path: PathBuf,
    },
    /// 觸發模型下載（Manifest 解析 `[待確認規格]`）。
    Download {
        /// 模型種類
        kind: ModelKind,
        /// 來源標記（`artifact`／`manual`）
        source: String,
    },
}

/// 任務提交失敗原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModelTaskError {
    /// 佇列已滿
    #[error("模型任務佇列已滿")]
    QueueFull,
    /// 背景工作已停止
    #[error("模型任務工作已停止")]
    WorkerStopped,
}

impl ModelTaskError {
    /// HTTP 映射狀態碼。
    pub const fn http_status(self) -> u16 {
        match self {
            Self::QueueFull => 429,
            Self::WorkerStopped => 503,
        }
    }
}

/// 雙模型狀態共享 Handle。
///
/// 可同時掛載為 Bevy ECS `Resource`（供 GM `[props` 查詢）與
/// `AdminAppState` 的 HTTP Handle，兩邊看到同一份狀態。
#[derive(Clone, Resource)]
pub struct AiModelRuntime {
    inner: Arc<AiModelRuntimeInner>,
}

struct AiModelRuntimeInner {
    status: Arc<Mutex<RuntimeModelStatus>>,
    tasks: mpsc::Sender<ModelTaskRequest>,
    tasks_rx: Mutex<Option<mpsc::Receiver<ModelTaskRequest>>>,
    lightgbm: Mutex<Option<Arc<LightGbmRuntime>>>,
    circuit_breaker: Option<Arc<AiCircuitBreaker>>,
    inflight: [AtomicBool; 2],
}

impl fmt::Debug for AiModelRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiModelRuntime")
            .field("status", &self.status_snapshot())
            .field("inflight", &self.inflight_kinds().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl AiModelRuntime {
    /// 以既有狀態建立 runtime 並掛載熔斷器（可選）。
    pub fn new(
        status: Arc<Mutex<RuntimeModelStatus>>,
        lightgbm: Option<Arc<LightGbmRuntime>>,
        circuit_breaker: Option<Arc<AiCircuitBreaker>>,
    ) -> Self {
        Self::with_capacity(
            status,
            lightgbm,
            circuit_breaker,
            MODEL_DOWNLOAD_COMMAND_CAPACITY,
        )
    }

    /// 以指定佇列容量建立 runtime。
    pub fn with_capacity(
        status: Arc<Mutex<RuntimeModelStatus>>,
        lightgbm: Option<Arc<LightGbmRuntime>>,
        circuit_breaker: Option<Arc<AiCircuitBreaker>>,
        capacity: usize,
    ) -> Self {
        let (tasks, tasks_rx) = mpsc::channel(capacity.max(1));
        Self {
            inner: Arc::new(AiModelRuntimeInner {
                status,
                tasks,
                tasks_rx: Mutex::new(Some(tasks_rx)),
                lightgbm: Mutex::new(lightgbm),
                circuit_breaker,
                inflight: [AtomicBool::new(false), AtomicBool::new(false)],
            }),
        }
    }

    /// 建立唯讀共享狀態（供見證 `RuntimeModelStatus` 的既有元件共用）。
    pub fn shared_status(status: RuntimeModelStatus) -> Arc<Mutex<RuntimeModelStatus>> {
        Arc::new(Mutex::new(status))
    }

    /// 目前狀態快照。
    pub fn status_snapshot(&self) -> RuntimeModelStatus {
        lock_mutex(&self.inner.status).clone()
    }

    /// 以整份狀態取代目前快照。
    pub fn replace_status(&self, status: RuntimeModelStatus) {
        *lock_mutex(&self.inner.status) = status;
    }

    /// 目前開關狀態。
    pub fn toggles(&self) -> DualModelToggles {
        self.status_snapshot().toggles()
    }

    /// 嘗試切換單一模型開關；被熔斷器阻擋時回傳原因。
    pub fn set_toggle(&self, kind: ModelKind, enabled: bool) -> Result<DualModelToggles, String> {
        if let Some(breaker) = self.inner.circuit_breaker.as_deref()
            && breaker.state()
                == crate::core::ecs::systems::ai_circuit_breaker::AiCircuitState::Open
        {
            return Err("LLM 熔斷器開啟中，請待恢復或重置後再開啟 LLM".to_string());
        }
        let mut status = lock_mutex(&self.inner.status);
        status.set_toggle(kind, enabled);
        Ok(status.toggles())
    }

    /// 依狀態轉移規則更新模型狀態；非法轉移回傳 [`ModelStateError`]。
    pub fn try_transition(
        &self,
        kind: ModelKind,
        next: LocalModelState,
    ) -> Result<RuntimeModelStatus, ModelStateError> {
        let mut status = lock_mutex(&self.inner.status);
        status.try_transition(kind, next)?;
        Ok(status.clone())
    }

    /// 目前 LightGBM runtime（若已掛載）。
    pub fn lightgbm(&self) -> Option<Arc<LightGbmRuntime>> {
        lock_mutex(&self.inner.lightgbm).clone()
    }

    /// 掛載或替換 LightGBM runtime。
    pub fn set_lightgbm(&self, runtime: Option<Arc<LightGbmRuntime>>) {
        *lock_mutex(&self.inner.lightgbm) = runtime;
    }

    /// 目前熔斷器狀態（未掛載時為 `None`）。
    pub fn circuit_breaker(&self) -> Option<&Arc<AiCircuitBreaker>> {
        self.inner.circuit_breaker.as_ref()
    }

    /// 指定模型是否有下載在途。
    pub fn is_download_inflight(&self, kind: ModelKind) -> bool {
        self.inflight_slot(kind).load(Ordering::SeqCst)
    }

    /// 目前有下載在途的模型種類。
    pub fn inflight_kinds(&self) -> impl Iterator<Item = ModelKind> + '_ {
        ModelKind::ALL
            .into_iter()
            .filter(|kind| self.is_download_inflight(*kind))
    }

    /// 嘗試標記下載在途；已存在時回傳 `false`（防重複觸發）。
    pub fn try_begin_download(&self, kind: ModelKind) -> bool {
        !self.inflight_slot(kind).swap(true, Ordering::SeqCst)
    }

    /// 結束下載在途標記。
    pub fn end_download(&self, kind: ModelKind) {
        self.inflight_slot(kind).store(false, Ordering::SeqCst);
    }

    fn inflight_slot(&self, kind: ModelKind) -> &AtomicBool {
        match kind {
            ModelKind::Llm => &self.inner.inflight[0],
            ModelKind::LightGbm => &self.inner.inflight[1],
        }
    }

    /// 非阻塞投遞背景任務。
    pub fn try_submit(&self, request: ModelTaskRequest) -> Result<(), ModelTaskError> {
        match self.inner.tasks.try_send(request) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(ModelTaskError::QueueFull),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(ModelTaskError::WorkerStopped),
        }
    }

    /// 取出背景任務接收端（僅能取用一次；已取用時回傳 `None`）。
    pub fn take_task_receiver(&self) -> Option<mpsc::Receiver<ModelTaskRequest>> {
        lock_mutex(&self.inner.tasks_rx).take()
    }
}

/// 阻塞式下載處理與持久化介面（測試可注入腳本化實作）。
pub trait ModelDownloadExecutor: Send + Sync + 'static {
    /// 執行下載；成功時回傳最終狀態（通常為 `Ready`）。
    fn download(&self, kind: ModelKind, source: &str) -> Result<LocalModelState, String>;

    /// 持久化模型狀態（SQLite WAL）。
    fn persist(&self, kind: ModelKind, state: &LocalModelState) -> Result<(), String>;
}

/// 啟動專屬背景工作，循序處理 [`ModelTaskRequest`]。
///
/// 僅在既有 Tokio runtime 內以 `spawn_blocking` 啟動；每次下載結束都會清除
/// 在途標記並回報 [`ModelTaskEvent`]。專案未引入 `reqwest` 等 HTTP 用戶端，
/// 因此預設執行器一律回傳 `SourceUnconfigured`（`[待確認規格]`）。
pub fn spawn_model_task_worker(
    runtime: AiModelRuntime,
    executor: Arc<dyn ModelDownloadExecutor>,
    events: Option<mpsc::Sender<ModelTaskEvent>>,
) -> Result<(), ModelTaskError> {
    let Some(mut receiver) = runtime.take_task_receiver() else {
        return Err(ModelTaskError::WorkerStopped);
    };
    // 以弱引用避免背景工作持有 runtime 強引用，否則發送端永遠不會被釋放，
    // 阻斷 Tokio runtime 關機時的阻塞執行緒回收。
    let weak = Arc::downgrade(&runtime.inner);
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| ModelTaskError::WorkerStopped)?;
    handle.spawn_blocking(move || {
        while let Some(request) = receiver.blocking_recv() {
            let Some(inner) = weak.upgrade() else {
                break;
            };
            run_task(
                &AiModelRuntime { inner },
                executor.as_ref(),
                request,
                events.as_ref(),
            );
        }
    });
    Ok(())
}

fn run_task(
    runtime: &AiModelRuntime,
    executor: &dyn ModelDownloadExecutor,
    request: ModelTaskRequest,
    events: Option<&mpsc::Sender<ModelTaskEvent>>,
) {
    match request {
        ModelTaskRequest::Download { kind, source } => {
            // 先進入 `Downloading { 0 }`：狀態機僅允許 `NotDownloaded`／`Ready`／
            // `Corrupted` 經此狀態轉為 `Ready`，避免非法轉移被靜默丟棄。
            let previous_state = runtime.status_snapshot().state(kind).clone();
            if let Ok(status) =
                runtime.try_transition(kind, LocalModelState::Downloading { progress_pct: 0 })
            {
                runtime.replace_status(status);
            }
            let result = executor.download(kind, &source);
            runtime.end_download(kind);
            match result {
                Ok(LocalModelState::Ready {
                    version,
                    sha256,
                    local_path,
                }) => {
                    let state = LocalModelState::Ready {
                        version,
                        sha256,
                        local_path,
                    };
                    if let Err(reason) = executor.persist(kind, &state) {
                        warn!(kind = kind.as_str(), %reason, "模型狀態持久化失敗");
                        notify(events, ModelTaskEvent::Failed { kind, reason });
                        return;
                    }
                    if let Ok(status) = runtime.try_transition(kind, state.clone()) {
                        runtime.replace_status(status);
                    }
                    info!(
                        kind = kind.as_str(),
                        state = state.status_code(),
                        "模型下載完成"
                    );
                    notify(events, ModelTaskEvent::Persisted { kind, state });
                }
                Ok(state) => {
                    warn!(
                        kind = kind.as_str(),
                        state = state.status_code(),
                        "模型下載執行器未回傳就緒狀態，保留目前狀態"
                    );
                    notify(
                        events,
                        ModelTaskEvent::Failed {
                            kind,
                            reason: format!("下載結果非 Ready：{}", state.status_code()),
                        },
                    );
                }
                Err(reason) => {
                    // 失敗時回到下載前的狀態，避免模型卡在 `downloading`。
                    if let Ok(status) = runtime.try_transition(kind, previous_state) {
                        runtime.replace_status(status);
                    }
                    warn!(kind = kind.as_str(), %reason, "模型下載失敗");
                    notify(events, ModelTaskEvent::Failed { kind, reason });
                }
            }
        }
        ModelTaskRequest::ReloadLightGbm { path } => {
            reload_lightgbm(runtime, executor, &path, events);
        }
    }
}

fn reload_lightgbm(
    runtime: &AiModelRuntime,
    executor: &dyn ModelDownloadExecutor,
    path: &Path,
    events: Option<&mpsc::Sender<ModelTaskEvent>>,
) {
    let Some(lightgbm) = runtime.lightgbm() else {
        notify(
            events,
            ModelTaskEvent::Failed {
                kind: ModelKind::LightGbm,
                reason: "LightGBM runtime 未掛載".to_string(),
            },
        );
        return;
    };
    let outcome = match lightgbm.reload_in_background(path.to_path_buf()) {
        Ok(ticket) => match ticket.wait_timeout(LIGHTGBM_RELOAD_WAIT) {
            Ok(info) => {
                // `[待確認規格]`：熱重載不重算 SHA-256，先以 `unverified` 佔位，
                // 待模型 Manifest 校驗流程定案後改為實際雜湊值。
                let state = LocalModelState::ready(
                    info.generation().to_string(),
                    "unverified",
                    info.path().display().to_string(),
                );
                match state {
                    Ok(state) => {
                        if let Err(reason) = executor.persist(ModelKind::LightGbm, &state) {
                            warn!(%reason, "LightGBM 熱載入狀態持久化失敗");
                        }
                        if let Ok(status) = runtime.try_transition(
                            ModelKind::LightGbm,
                            LocalModelState::Downloading { progress_pct: 0 },
                        ) {
                            runtime.replace_status(status);
                        }
                        if let Ok(status) = runtime.try_transition(ModelKind::LightGbm, state) {
                            runtime.replace_status(status);
                        }
                        info!(
                            generation = info.generation(),
                            feature_count = info.feature_count(),
                            "LightGBM 模型熱載入完成"
                        );
                        LightGbmReloadOutcome::Loaded {
                            generation: info.generation(),
                            feature_count: info.feature_count(),
                            class_count: info.class_count(),
                            path: info.path().to_path_buf(),
                        }
                    }
                    Err(error) => LightGbmReloadOutcome::Failed {
                        reason: error.to_string(),
                    },
                }
            }
            Err(error) => LightGbmReloadOutcome::Failed {
                reason: error.to_string(),
            },
        },
        Err(error) => LightGbmReloadOutcome::Failed {
            reason: error.to_string(),
        },
    };

    match outcome {
        LightGbmReloadOutcome::Loaded { .. } => notify(
            events,
            ModelTaskEvent::Persisted {
                kind: ModelKind::LightGbm,
                state: runtime.status_snapshot().state(ModelKind::LightGbm).clone(),
            },
        ),
        LightGbmReloadOutcome::AlreadyInFlight => {
            debug!("LightGBM 熱載入已有請求在途，本次忽略");
        }
        LightGbmReloadOutcome::Failed { reason } => {
            warn!(%reason, "LightGBM 熱載入失敗，保留舊模型");
            notify(
                events,
                ModelTaskEvent::Failed {
                    kind: ModelKind::LightGbm,
                    reason,
                },
            );
        }
    }
}

fn notify(events: Option<&mpsc::Sender<ModelTaskEvent>>, event: ModelTaskEvent) {
    if let Some(sender) = events
        && sender.try_send(event).is_err()
    {
        debug!("模型任務事件通道已滿或關閉，丟棄本次事件");
    }
}

/// 預設執行器：HTTP 用戶端選型未定案，下載一律回傳 `SourceUnconfigured`。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredModelExecutor;

impl ModelDownloadExecutor for UnconfiguredModelExecutor {
    fn download(&self, _kind: ModelKind, _source: &str) -> Result<LocalModelState, String> {
        Err("模型下載來源未設定（HTTP 用戶端選型待確認規格）".to_string())
    }

    fn persist(&self, _kind: ModelKind, _state: &LocalModelState) -> Result<(), String> {
        Ok(())
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("AI 模型 runtime 鎖已中毒，取用內部值復原");
            poisoned.into_inner()
        }
    }
}

/// 以 SQLite 落盤模型狀態的執行器（供 `main` 啟動背景工作使用）。
///
/// `[待確認規格]`：下載本體仍待 Manifest／HTTP 用戶端選型；此處的下載一律
/// 回傳未設定錯誤，僅 `persist` 具備實際行為。
#[derive(Clone)]
pub struct SqliteModelStateExecutor {
    store: crate::persistence::SqliteAiStore,
    handle: tokio::runtime::Handle,
}

impl SqliteModelStateExecutor {
    /// 以既有 SQLite 儲存與目前 Tokio runtime 建立執行器。
    pub fn new(store: crate::persistence::SqliteAiStore, handle: tokio::runtime::Handle) -> Self {
        Self { store, handle }
    }
}

impl ModelDownloadExecutor for SqliteModelStateExecutor {
    fn download(&self, _kind: ModelKind, _source: &str) -> Result<LocalModelState, String> {
        Err("模型下載來源未設定（HTTP 用戶端與 Manifest 規格待確認）".to_string())
    }

    fn persist(&self, kind: ModelKind, state: &LocalModelState) -> Result<(), String> {
        // 背景工作位於 `spawn_blocking` 執行緒，以既有 runtime Handle 等待
        // SQLite 寫入（該介面本身再切至阻塞執行緒池）。
        self.handle
            .block_on(self.store.upsert_model_artifact(kind, state))
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_is_independent_and_inflight_guard_prevents_duplicate() {
        let runtime = AiModelRuntime::new(
            AiModelRuntime::shared_status(RuntimeModelStatus::default()),
            None,
            None,
        );
        let toggles = runtime
            .set_toggle(ModelKind::Llm, true)
            .expect("無熔斷器時應可切換");
        assert!(toggles.llm_enabled);
        assert!(!toggles.lightgbm_enabled);

        assert!(runtime.try_begin_download(ModelKind::LightGbm));
        assert!(!runtime.try_begin_download(ModelKind::LightGbm));
        assert_eq!(
            runtime.inflight_kinds().collect::<Vec<_>>(),
            vec![ModelKind::LightGbm]
        );
        runtime.end_download(ModelKind::LightGbm);
        assert!(runtime.try_begin_download(ModelKind::LightGbm));
    }

    #[test]
    fn illegal_transition_keeps_previous_status() {
        let runtime = AiModelRuntime::new(
            AiModelRuntime::shared_status(RuntimeModelStatus::default()),
            None,
            None,
        );
        let ready = LocalModelState::ready("v1", "sha", "/models/a.txt").expect("測試狀態應合法");
        assert!(runtime.try_transition(ModelKind::Llm, ready).is_err());
        assert!(
            runtime
                .status_snapshot()
                .state(ModelKind::Llm)
                .is_not_downloaded()
        );
    }
}
