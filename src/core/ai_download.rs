//! 模型按需下載工作器（`AI-02a`）。
//!
//! 本模組完全獨立於 Bevy ECS Tick 與網路 Session；所有請求透過**有界**
//! [`tokio::sync::mpsc`] 通道投遞，由專屬 Tokio 背景任務消費。同一 [`ModelKind`]
//! 同時僅允許一筆下載在途，避免重複觸發與競爭同一個目的地檔案。
//!
//! 下載流程：
//! 1. 於背景任務取得 [`ModelFetcher`] 串流（HTTP 用戶端選型 `[待確認規格]`）。
//! 2. 每個區塊以 [`tokio::task::spawn_blocking`] 寫入 `*.part` 暫存檔。
//! 3. 完成後以 [`tokio::task::spawn_blocking`] 計算 SHA-256 並比對。
//! 4. 校驗通過才以 `rename` 原子替換目的地；任一失敗皆清除暫存檔並標記
//!    [`LocalModelState::Corrupted`]。
//!
//! `[待確認規格]`：
//! - Manifest URL／版本號／雜湊來源格式。
//! - HTTP 用戶端選型（`reqwest` 等）；本模組僅定義 [`ModelFetcher`] 介面，
//!   未設定時 [`UnconfiguredModelFetcher`] 一律回傳 [`ModelFetchError::Unconfigured`]。
//! - `sha256` 的編碼長度與正規化格式（沿用 `AI-01a` 的「非空白字串」約定）。
//! - 進度百分比在來源未提供總長度時維持 0。

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::core::ecs::systems::ai_model::{
    LocalModelState, ModelKind, ModelStateError, RuntimeModelStatus, mark_corrupted, mark_ready,
    start_download, transition_local_state,
};

/// 預設有界請求佇列容量。
pub const DEFAULT_MODEL_DOWNLOAD_QUEUE_CAPACITY: usize = 8;

/// 模型下載請求（欄位私有，必須經由 [`ModelDownloadRequest::new`] 驗證）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloadRequest {
    kind: ModelKind,
    version: String,
    source_url: String,
    expected_sha256: String,
    destination: PathBuf,
}

impl ModelDownloadRequest {
    /// 建立下載請求並驗證必要欄位。
    ///
    /// 僅做純字串／路徑形狀檢查；磁碟路徑是否存在由背景工作以
    /// [`tokio::task::spawn_blocking`] 驗證，避免在呼叫端執行阻塞 I/O。
    pub fn new(
        kind: ModelKind,
        version: impl Into<String>,
        source_url: impl Into<String>,
        expected_sha256: impl Into<String>,
        destination: impl Into<PathBuf>,
    ) -> Result<Self, ModelDownloadError> {
        let version = non_empty(version.into(), "version")?;
        let source_url = non_empty(source_url.into(), "source_url")?;
        let expected_sha256 = non_empty(expected_sha256.into(), "expected_sha256")?.to_lowercase();
        let destination = validate_destination_shape(destination.into())?;
        Ok(Self {
            kind,
            version,
            source_url,
            expected_sha256,
            destination,
        })
    }

    /// 模型種類。
    pub const fn kind(&self) -> ModelKind {
        self.kind
    }

    /// 模型版本。
    pub fn version(&self) -> &str {
        self.version.as_str()
    }

    /// 下載來源 URL（Manifest／artifact 格式 `[待確認規格]`）。
    pub fn source_url(&self) -> &str {
        self.source_url.as_str()
    }

    /// 預期 SHA-256（已正規化為小寫）。
    pub fn expected_sha256(&self) -> &str {
        self.expected_sha256.as_str()
    }

    /// 最終目的地檔案路徑。
    pub fn destination(&self) -> &Path {
        self.destination.as_path()
    }
}

/// 下載來源串流型別（每個項目為一個資料區塊或中斷錯誤）。
pub type ModelChunkStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, ModelFetchError>> + Send>>;

/// 下載來源查詢 Future 型別。
pub type ModelFetchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ModelFetchResponse, ModelFetchError>> + Send + 'a>>;

/// 下載來源回應：可選總長度與位元組串流。
pub struct ModelFetchResponse {
    total_bytes: Option<u64>,
    chunks: ModelChunkStream,
}

impl ModelFetchResponse {
    /// 建立下載來源回應。
    pub fn new(total_bytes: Option<u64>, chunks: ModelChunkStream) -> Self {
        Self {
            total_bytes,
            chunks,
        }
    }

    /// 來源宣告的總位元組數；未知時為 [`None`]。
    pub const fn total_bytes(&self) -> Option<u64> {
        self.total_bytes
    }

    /// 取得位元組串流。
    pub fn into_chunks(self) -> ModelChunkStream {
        self.chunks
    }
}

/// 模型下載來源錯誤。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ModelFetchError {
    /// HTTP 用戶端尚未選型或未設定下載來源。
    #[error("模型下載來源未設定（HTTP 用戶端選型待確認規格）")]
    Unconfigured,
    /// 串流中途斷線／取消。
    #[error("模型下載串流中斷：{0}")]
    Interrupted(String),
    /// 來源端其他錯誤。
    #[error("模型下載來源失敗：{0}")]
    Failed(String),
}

/// 模型下載來源抽象。
///
/// 具體 HTTP 用戶端選型為 `[待確認規格]`；AI-02b 或後續任務可注入實作，
/// 測試則以腳本化來源模擬中斷與雜湊錯誤。
pub trait ModelFetcher: Send + Sync + 'static {
    /// 依請求取得下載串流。
    fn fetch<'a>(&'a self, request: &'a ModelDownloadRequest) -> ModelFetchFuture<'a>;
}

/// 未設定來源時的實作：一律回傳 [`ModelFetchError::Unconfigured`]。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredModelFetcher;

impl ModelFetcher for UnconfiguredModelFetcher {
    fn fetch<'a>(&'a self, _request: &'a ModelDownloadRequest) -> ModelFetchFuture<'a> {
        Box::pin(async { Err(ModelFetchError::Unconfigured) })
    }
}

/// 下載成功結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownloadSuccess {
    kind: ModelKind,
    version: String,
    sha256: String,
    local_path: PathBuf,
}

impl ModelDownloadSuccess {
    /// 模型種類。
    pub const fn kind(&self) -> ModelKind {
        self.kind
    }

    /// 模型版本。
    pub fn version(&self) -> &str {
        self.version.as_str()
    }

    /// 實際計算並通過比對的 SHA-256（小寫十六進位）。
    pub fn sha256(&self) -> &str {
        self.sha256.as_str()
    }

    /// 完成原子替換後的目的地路徑。
    pub fn local_path(&self) -> &Path {
        self.local_path.as_path()
    }
}

/// 單筆下載完成後回傳的票據。
pub type ModelDownloadTicket = oneshot::Receiver<Result<ModelDownloadSuccess, ModelDownloadError>>;

/// 模型下載錯誤。
#[derive(Debug, Error)]
pub enum ModelDownloadError {
    /// 請求缺少必要欄位。
    #[error("模型下載請求缺少必要欄位：{0}")]
    MissingField(&'static str),
    /// 目標路徑形狀或所在目錄無效。
    #[error("模型下載目標路徑無效：{0}")]
    InvalidDestination(String),
    /// 佇列容量不得為 0。
    #[error("模型下載佇列容量必須大於 0")]
    InvalidCapacity,
    /// 缺少 Tokio 執行環境，無法啟動背景工作。
    #[error("模型下載工作器未啟動（缺少 Tokio 執行環境）")]
    RuntimeUnavailable,
    /// 同一模型已有下載在途。
    #[error("模型 {kind:?} 已有下載進行中")]
    AlreadyInFlight {
        /// 重複觸發的模型種類
        kind: ModelKind,
    },
    /// 有界佇列已滿。
    #[error("模型下載佇列已滿（容量 {capacity}）")]
    QueueFull {
        /// 佇列容量
        capacity: usize,
    },
    /// 工作器已停止或通道關閉。
    #[error("模型下載工作器已停止")]
    WorkerStopped,
    /// 來源未設定。
    #[error("模型下載來源未設定（HTTP 用戶端選型待確認規格）")]
    SourceUnconfigured,
    /// 串流中斷。
    #[error("模型下載中斷：{0}")]
    Interrupted(String),
    /// 來源端其他錯誤。
    #[error("模型下載來源失敗：{0}")]
    SourceFailed(String),
    /// SHA-256 校驗不符。
    #[error("模型 SHA-256 校驗不符（預期 {expected}，實際 {actual}）")]
    ChecksumMismatch {
        /// 請求預期雜湊
        expected: String,
        /// 實際檔案雜湊
        actual: String,
    },
    /// 檔案 I/O 失敗。
    #[error("模型檔案 I/O 失敗（{path}）：{source}")]
    Io {
        /// 失敗路徑
        path: PathBuf,
        /// 底層錯誤
        #[source]
        source: std::io::Error,
    },
    /// 背景任務 Join 失敗。
    #[error("模型下載背景工作失敗：{0}")]
    WorkerJoin(String),
    /// 模型狀態轉移失敗。
    #[error("模型下載狀態非法：{0}")]
    State(String),
}

/// 有界背景下載工作器。
///
/// 僅持有通道與共享狀態，實際下載在 [`tokio::spawn`] 的背景任務執行；
/// 呼叫端以 [`ModelDownloadWorker::try_submit`] 非阻塞投遞並透過票據等待結果。
pub struct ModelDownloadWorker {
    sender: Option<mpsc::Sender<DownloadJob>>,
    status: Arc<Mutex<RuntimeModelStatus>>,
    inflight: Arc<Mutex<HashSet<ModelKind>>>,
    capacity: usize,
    join: Option<JoinHandle<()>>,
}

/// 內部下載工作項目。
struct DownloadJob {
    request: ModelDownloadRequest,
    ticket: oneshot::Sender<Result<ModelDownloadSuccess, ModelDownloadError>>,
}

impl ModelDownloadWorker {
    /// 建立並啟動工作器（使用全新的安全預設狀態）。
    pub fn spawn(
        fetcher: Arc<dyn ModelFetcher>,
        capacity: usize,
    ) -> Result<Self, ModelDownloadError> {
        Self::spawn_with_status(
            fetcher,
            capacity,
            Arc::new(Mutex::new(RuntimeModelStatus::default())),
        )
    }

    /// 建立並啟動工作器，共用外部狀態快照。
    pub fn spawn_with_status(
        fetcher: Arc<dyn ModelFetcher>,
        capacity: usize,
        status: Arc<Mutex<RuntimeModelStatus>>,
    ) -> Result<Self, ModelDownloadError> {
        if capacity == 0 {
            return Err(ModelDownloadError::InvalidCapacity);
        }
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| ModelDownloadError::RuntimeUnavailable)?;
        let (sender, receiver) = mpsc::channel(capacity);
        let inflight = Arc::new(Mutex::new(HashSet::new()));
        let join = handle.spawn(worker_loop(
            receiver,
            fetcher,
            Arc::clone(&status),
            Arc::clone(&inflight),
        ));
        Ok(Self {
            sender: Some(sender),
            status,
            inflight,
            capacity,
            join: Some(join),
        })
    }

    /// 目前共享狀態快照。
    pub fn status(&self) -> RuntimeModelStatus {
        lock_unpoisoned(&self.status).clone()
    }

    /// 目前有下載在途的模型種類。
    pub fn inflight_kinds(&self) -> HashSet<ModelKind> {
        lock_unpoisoned(&self.inflight).clone()
    }

    /// 非阻塞投遞下載請求。
    ///
    /// 同一模型已有在途下載時回傳 [`ModelDownloadError::AlreadyInFlight`]；
    /// 佇列已滿或工作器停止時不會阻塞呼叫端。
    pub fn try_submit(
        &self,
        request: ModelDownloadRequest,
    ) -> Result<ModelDownloadTicket, ModelDownloadError> {
        let kind = request.kind();
        self.reserve(kind)?;
        let Some(sender) = self.sender.as_ref() else {
            self.release(kind);
            return Err(ModelDownloadError::WorkerStopped);
        };
        let (ticket_tx, ticket_rx) = oneshot::channel();
        match sender.try_send(DownloadJob {
            request,
            ticket: ticket_tx,
        }) {
            Ok(()) => Ok(ticket_rx),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.release(kind);
                Err(ModelDownloadError::QueueFull {
                    capacity: self.capacity,
                })
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.release(kind);
                Err(ModelDownloadError::WorkerStopped)
            }
        }
    }

    /// 非同步投遞下載請求（佇列滿時等待，不阻塞執行緒）。
    pub async fn submit(
        &self,
        request: ModelDownloadRequest,
    ) -> Result<ModelDownloadTicket, ModelDownloadError> {
        let kind = request.kind();
        self.reserve(kind)?;
        let Some(sender) = self.sender.as_ref() else {
            self.release(kind);
            return Err(ModelDownloadError::WorkerStopped);
        };
        let (ticket_tx, ticket_rx) = oneshot::channel();
        if sender
            .send(DownloadJob {
                request,
                ticket: ticket_tx,
            })
            .await
            .is_err()
        {
            self.release(kind);
            return Err(ModelDownloadError::WorkerStopped);
        }
        Ok(ticket_rx)
    }

    /// 關閉通道，等待佇列排空與背景任務結束。
    pub async fn shutdown(mut self) -> Result<(), ModelDownloadError> {
        self.sender.take();
        if let Some(join) = self.join.take() {
            join.await
                .map_err(|error| ModelDownloadError::WorkerJoin(error.to_string()))?;
        }
        Ok(())
    }

    fn reserve(&self, kind: ModelKind) -> Result<(), ModelDownloadError> {
        let mut inflight = lock_unpoisoned(&self.inflight);
        if !inflight.insert(kind) {
            return Err(ModelDownloadError::AlreadyInFlight { kind });
        }
        Ok(())
    }

    fn release(&self, kind: ModelKind) {
        lock_unpoisoned(&self.inflight).remove(&kind);
    }
}

/// 在途集合的 RAII 移除器；即使背景任務提前結束也會清除記錄。
struct InflightGuard {
    kind: ModelKind,
    inflight: Arc<Mutex<HashSet<ModelKind>>>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        lock_unpoisoned(&self.inflight).remove(&self.kind);
    }
}

/// 背景工作主迴圈：逐筆消費請求，維持有界與防重複。
async fn worker_loop(
    mut receiver: mpsc::Receiver<DownloadJob>,
    fetcher: Arc<dyn ModelFetcher>,
    status: Arc<Mutex<RuntimeModelStatus>>,
    inflight: Arc<Mutex<HashSet<ModelKind>>>,
) {
    while let Some(job) = receiver.recv().await {
        let kind = job.request.kind();
        let _guard = InflightGuard {
            kind,
            inflight: Arc::clone(&inflight),
        };
        let outcome = execute_download(fetcher.as_ref(), &job.request, &status).await;
        if let Err(error) = &outcome {
            warn!(
                kind = kind.as_str(),
                version = job.request.version(),
                %error,
                "模型下載失敗"
            );
        }
        // 呼叫端捨棄票據屬正常情況，忽略傳送失敗。
        let _ = job.ticket.send(outcome);
    }
}

/// 執行單筆下載，並在任一失敗時清理暫存檔與標記 `Corrupted`。
async fn execute_download(
    fetcher: &dyn ModelFetcher,
    request: &ModelDownloadRequest,
    status: &Mutex<RuntimeModelStatus>,
) -> Result<ModelDownloadSuccess, ModelDownloadError> {
    let kind = request.kind();
    mark_downloading(status, kind)?;

    let part_path = match part_path_for(request.destination()) {
        Ok(path) => path,
        Err(error) => {
            mark_corrupted_with(status, kind, &error);
            return Err(error);
        }
    };

    let outcome = run_download(fetcher, request, status, part_path.clone()).await;
    if let Err(error) = &outcome {
        if let Err(cleanup_error) = cleanup_part(&part_path).await {
            warn!(
                path = %part_path.display(),
                %cleanup_error,
                "模型暫存檔清理失敗"
            );
        }
        mark_corrupted_with(status, kind, error);
    }
    outcome
}

/// 取得來源串流、寫入暫存檔並校驗提交。
async fn run_download(
    fetcher: &dyn ModelFetcher,
    request: &ModelDownloadRequest,
    status: &Mutex<RuntimeModelStatus>,
    part_path: PathBuf,
) -> Result<ModelDownloadSuccess, ModelDownloadError> {
    let kind = request.kind();
    let expected_sha256 = request.expected_sha256().to_string();
    let version = request.version().to_string();
    let destination = request.destination().to_path_buf();

    let prepare_path = part_path.clone();
    let mut file = Some(blocking(move || prepare_part_file(&prepare_path)).await?);

    let response = fetcher
        .fetch(request)
        .await
        .map_err(|error| map_fetch_error(kind, error))?;
    let total_bytes = response.total_bytes();
    let mut chunks = response.into_chunks();
    let mut written: u64 = 0;
    let mut last_progress: u8 = 0;

    while let Some(chunk) = chunks.next().await {
        let data = chunk.map_err(|error| map_fetch_error(kind, error))?;
        if data.is_empty() {
            continue;
        }
        let current = file
            .take()
            .ok_or_else(|| ModelDownloadError::State("暫存檔控點遺失".to_string()))?;
        let write_path = part_path.clone();
        let written_bytes = data.len() as u64;
        file = Some(blocking(move || write_chunk(current, write_path, data)).await?);
        written = written.saturating_add(written_bytes);

        if let Some(total) = total_bytes.filter(|total| *total > 0) {
            let pct = u8::try_from(written.saturating_mul(100) / total).unwrap_or(100);
            let pct = pct.min(100);
            if pct > last_progress {
                last_progress = pct;
                update_progress(status, kind, pct);
            }
        }
    }
    drop(file);

    let commit_path = part_path.clone();
    let commit_dest = destination.clone();
    let expected = expected_sha256.clone();
    let actual_sha256 =
        blocking(move || verify_and_commit(&commit_path, &commit_dest, &expected)).await?;

    mark_ready_with(
        status,
        kind,
        version.clone(),
        actual_sha256.clone(),
        destination.clone(),
    )?;
    Ok(ModelDownloadSuccess {
        kind,
        version,
        sha256: actual_sha256,
        local_path: destination,
    })
}

/// 以阻塞執行緒執行一段 I/O 或雜湊工作。
async fn blocking<T, F>(work: F) -> Result<T, ModelDownloadError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ModelDownloadError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ModelDownloadError::WorkerJoin(error.to_string()))?
}

/// 驗證目標路徑形狀（純字串／路徑檢查，不讀取磁碟）。
fn validate_destination_shape(destination: PathBuf) -> Result<PathBuf, ModelDownloadError> {
    if destination.as_os_str().is_empty() {
        return Err(ModelDownloadError::InvalidDestination(
            "目的路徑為空".to_string(),
        ));
    }
    if destination.file_name().is_none() {
        return Err(ModelDownloadError::InvalidDestination(format!(
            "目的路徑缺少檔名：{}",
            destination.display()
        )));
    }
    let raw = destination.as_os_str().to_string_lossy();
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(ModelDownloadError::InvalidDestination(format!(
            "目的路徑指向目錄：{}",
            destination.display()
        )));
    }
    Ok(destination)
}

/// 由目的地推導 `*.part` 暫存檔路徑。
fn part_path_for(destination: &Path) -> Result<PathBuf, ModelDownloadError> {
    let name = destination.file_name().ok_or_else(|| {
        ModelDownloadError::InvalidDestination(format!(
            "目的路徑缺少檔名：{}",
            destination.display()
        ))
    })?;
    let mut part_name = name.to_os_string();
    part_name.push(".part");
    Ok(destination.with_file_name(part_name))
}

/// 建立（或清空）`*.part` 暫存檔；必須在阻塞執行緒內呼叫。
fn prepare_part_file(path: &Path) -> Result<File, ModelDownloadError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(ModelDownloadError::InvalidDestination(format!(
            "目的目錄不存在：{}",
            parent.display()
        )));
    }
    if path.is_dir() {
        return Err(ModelDownloadError::InvalidDestination(format!(
            "暫存路徑指向目錄：{}",
            path.display()
        )));
    }
    if path.exists() {
        fs::remove_file(path).map_err(|source| io_error(path, source))?;
    }
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|source| io_error(path, source))
}

/// 寫入單一資料區塊；必須在阻塞執行緒內呼叫。
fn write_chunk(mut file: File, path: PathBuf, data: Vec<u8>) -> Result<File, ModelDownloadError> {
    file.write_all(&data)
        .map_err(|source| io_error(&path, source))?;
    Ok(file)
}

/// 計算暫存檔 SHA-256，比對通過才原子替換目的地；必須在阻塞執行緒內呼叫。
fn verify_and_commit(
    part_path: &Path,
    destination: &Path,
    expected_sha256: &str,
) -> Result<String, ModelDownloadError> {
    let actual = sha256_file(part_path)?;
    if actual != expected_sha256 {
        let _ = fs::remove_file(part_path);
        return Err(ModelDownloadError::ChecksumMismatch {
            expected: expected_sha256.to_string(),
            actual,
        });
    }
    if destination.is_dir() {
        let _ = fs::remove_file(part_path);
        return Err(ModelDownloadError::InvalidDestination(format!(
            "目的路徑指向目錄：{}",
            destination.display()
        )));
    }
    fs::rename(part_path, destination).map_err(|source| {
        let _ = fs::remove_file(part_path);
        io_error(destination, source)
    })?;
    Ok(actual)
}

/// 串流計算檔案 SHA-256（小寫十六進位）。
fn sha256_file(path: &Path) -> Result<String, ModelDownloadError> {
    let mut file = File::open(path).map_err(|source| io_error(path, source))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| io_error(path, source))?;
        if read == 0 {
            break;
        }
        let segment = buffer
            .get(..read)
            .ok_or_else(|| ModelDownloadError::State("讀取緩衝區越界".to_string()))?;
        hasher.update(segment);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 清理暫存檔；不存在視為成功。
async fn cleanup_part(path: &Path) -> Result<(), ModelDownloadError> {
    let path = path.to_path_buf();
    blocking(move || remove_if_exists(&path)).await
}

/// 刪除檔案；`NotFound` 視為成功。
fn remove_if_exists(path: &Path) -> Result<(), ModelDownloadError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(path, source)),
    }
}

/// 將 [`ModelFetchError`] 轉換為 [`ModelDownloadError`]。
fn map_fetch_error(_kind: ModelKind, error: ModelFetchError) -> ModelDownloadError {
    match error {
        ModelFetchError::Unconfigured => ModelDownloadError::SourceUnconfigured,
        ModelFetchError::Interrupted(reason) => ModelDownloadError::Interrupted(reason),
        ModelFetchError::Failed(reason) => ModelDownloadError::SourceFailed(reason),
    }
}

/// 建立 I/O 錯誤。
fn io_error(path: &Path, source: std::io::Error) -> ModelDownloadError {
    ModelDownloadError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// 去除空白並驗證必要欄位。
fn non_empty(value: String, field: &'static str) -> Result<String, ModelDownloadError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ModelDownloadError::MissingField(field));
    }
    Ok(trimmed.to_string())
}

/// 取得未中毒或已中毒（取回內部值）的鎖定守衛。
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 將指定模型切換為 `Downloading { progress_pct: 0 }`。
///
/// 若殘留的 `Downloading` 進度不為 0（例如前一輪工作中斷），以重建快照方式
/// 安全歸零，避免非法轉移阻塞重試。
fn mark_downloading(
    status: &Mutex<RuntimeModelStatus>,
    kind: ModelKind,
) -> Result<(), ModelDownloadError> {
    let mut guard = lock_unpoisoned(status);
    let current = guard.state(kind).clone();
    match start_download(&current) {
        Ok(next) => guard
            .try_transition(kind, next)
            .map_err(|error| ModelDownloadError::State(error.to_string())),
        Err(_) => {
            let zero = LocalModelState::Downloading { progress_pct: 0 };
            let (toggles, llm_state, lightgbm_state) = std::mem::take(&mut *guard).into_parts();
            *guard = match kind {
                ModelKind::Llm => RuntimeModelStatus::new(toggles, zero, lightgbm_state),
                ModelKind::LightGbm => RuntimeModelStatus::new(toggles, llm_state, zero),
            };
            Ok(())
        }
    }
}

/// 更新下載進度；失敗僅記錄警告，不影響下載本體。
fn update_progress(status: &Mutex<RuntimeModelStatus>, kind: ModelKind, progress_pct: u8) {
    let mut guard = lock_unpoisoned(status);
    let current = guard.state(kind).clone();
    match transition_local_state(&current, LocalModelState::Downloading { progress_pct }) {
        Ok(next) => {
            if let Err(error) = guard.try_transition(kind, next) {
                warn!(kind = kind.as_str(), %error, "模型下載進度更新失敗");
            }
        }
        Err(error) => warn!(kind = kind.as_str(), %error, "模型下載進度非法"),
    }
}

/// 標記就緒；狀態轉移失敗時回傳錯誤（檔案已提交，需由上層重載狀態）。
fn mark_ready_with(
    status: &Mutex<RuntimeModelStatus>,
    kind: ModelKind,
    version: String,
    sha256: String,
    local_path: PathBuf,
) -> Result<(), ModelDownloadError> {
    let mut guard = lock_unpoisoned(status);
    let current = guard.state(kind).clone();
    let next = mark_ready(&current, version, sha256, local_path)
        .map_err(|error| ModelDownloadError::State(error.to_string()))?;
    guard
        .try_transition(kind, next)
        .map_err(|error: ModelStateError| ModelDownloadError::State(error.to_string()))
}

/// 標記損壞；失敗僅記錄警告（狀態可能已由其他路徑更新）。
fn mark_corrupted_with(
    status: &Mutex<RuntimeModelStatus>,
    kind: ModelKind,
    error: &ModelDownloadError,
) {
    let reason = error.to_string();
    let mut guard = lock_unpoisoned(status);
    let current = guard.state(kind).clone();
    match mark_corrupted(&current, reason.clone()) {
        Ok(next) => {
            if let Err(transition_error) = guard.try_transition(kind, next) {
                warn!(
                    kind = kind.as_str(),
                    %transition_error,
                    reason,
                    "模型損壞狀態標記失敗"
                );
            }
        }
        Err(state_error) => warn!(
            kind = kind.as_str(),
            %state_error,
            reason,
            "模型損壞狀態建立失敗"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use tempfile::tempdir;
    use tokio::sync::Notify;

    /// 腳本化來源：依序送出預設區塊，可模擬中途斷線。
    struct ScriptedFetcher {
        items: Vec<Result<Vec<u8>, ModelFetchError>>,
        total_bytes: Option<u64>,
    }

    impl ScriptedFetcher {
        fn new(items: Vec<Result<Vec<u8>, ModelFetchError>>, total_bytes: Option<u64>) -> Self {
            Self { items, total_bytes }
        }
    }

    impl ModelFetcher for ScriptedFetcher {
        fn fetch<'a>(&'a self, _request: &'a ModelDownloadRequest) -> ModelFetchFuture<'a> {
            let items = self.items.clone();
            let total = self.total_bytes;
            Box::pin(async move {
                Ok(ModelFetchResponse::new(
                    total,
                    Box::pin(stream::iter(items)),
                ))
            })
        }
    }

    /// 可閘控來源：等待 `gate` 訊號後才回傳串流，用於驗證防重複觸發。
    struct GateFetcher {
        gate: Arc<Notify>,
    }

    impl ModelFetcher for GateFetcher {
        fn fetch<'a>(&'a self, _request: &'a ModelDownloadRequest) -> ModelFetchFuture<'a> {
            let gate = Arc::clone(&self.gate);
            Box::pin(async move {
                gate.notified().await;
                let empty: Vec<Result<Vec<u8>, ModelFetchError>> = Vec::new();
                Ok(ModelFetchResponse::new(
                    Some(0),
                    Box::pin(stream::iter(empty)),
                ))
            })
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    fn request(
        destination: PathBuf,
        expected_sha256: impl Into<String>,
    ) -> Result<ModelDownloadRequest, ModelDownloadError> {
        ModelDownloadRequest::new(
            ModelKind::LightGbm,
            "v1.0.0",
            "https://example.invalid/lightgbm.txt",
            expected_sha256,
            destination,
        )
    }

    fn part_of(destination: &Path) -> PathBuf {
        let mut name = destination
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_default();
        name.push(".part");
        destination.with_file_name(name)
    }

    async fn await_ticket(
        ticket: ModelDownloadTicket,
    ) -> Result<ModelDownloadSuccess, ModelDownloadError> {
        ticket
            .await
            .map_err(|_| ModelDownloadError::WorkerStopped)?
    }

    #[tokio::test]
    async fn interrupted_download_is_corrupted_and_cleans_part_file()
    -> Result<(), ModelDownloadError> {
        let dir = tempdir().map_err(|source| io_error(Path::new("tempdir"), source))?;
        let destination = dir.path().join("lightgbm.txt");
        let fetcher = Arc::new(ScriptedFetcher::new(
            vec![
                Ok(b"partial".to_vec()),
                Err(ModelFetchError::Interrupted("connection reset".to_string())),
            ],
            Some(16),
        ));
        let worker = ModelDownloadWorker::spawn(fetcher, 2)?;

        let ticket =
            worker.try_submit(request(destination.clone(), sha256_hex(b"partial-rest"))?)?;
        let outcome = await_ticket(ticket).await;

        assert!(matches!(&outcome, Err(ModelDownloadError::Interrupted(_))));
        assert!(!destination.exists());
        assert!(!part_of(&destination).exists());
        assert!(worker.status().state(ModelKind::LightGbm).is_corrupted());

        worker.shutdown().await
    }

    #[tokio::test]
    async fn checksum_mismatch_is_corrupted_and_keeps_old_file() -> Result<(), ModelDownloadError> {
        let dir = tempdir().map_err(|source| io_error(Path::new("tempdir"), source))?;
        let destination = dir.path().join("lightgbm.txt");
        fs::write(&destination, b"old-model").map_err(|source| io_error(&destination, source))?;
        let fetcher = Arc::new(ScriptedFetcher::new(
            vec![Ok(b"new-model".to_vec())],
            Some(9),
        ));
        let worker = ModelDownloadWorker::spawn(fetcher, 2)?;

        let ticket = worker.try_submit(request(
            destination.clone(),
            sha256_hex(b"different-model"),
        )?)?;
        let outcome = await_ticket(ticket).await;

        assert!(matches!(
            &outcome,
            Err(ModelDownloadError::ChecksumMismatch { .. })
        ));
        assert!(!part_of(&destination).exists());
        assert_eq!(
            fs::read(&destination).map_err(|source| io_error(&destination, source))?,
            b"old-model"
        );
        assert!(worker.status().state(ModelKind::LightGbm).is_corrupted());

        worker.shutdown().await
    }

    #[tokio::test]
    async fn invalid_destination_returns_error_without_partial_file()
    -> Result<(), ModelDownloadError> {
        let dir = tempdir().map_err(|source| io_error(Path::new("tempdir"), source))?;
        let missing_dir = dir.path().join("missing");
        let destination = missing_dir.join("lightgbm.txt");
        let fetcher = Arc::new(ScriptedFetcher::new(vec![Ok(b"payload".to_vec())], Some(7)));
        let worker = ModelDownloadWorker::spawn(fetcher, 2)?;

        let ticket = worker.try_submit(request(destination.clone(), sha256_hex(b"payload"))?)?;
        let outcome = await_ticket(ticket).await;

        assert!(matches!(
            &outcome,
            Err(ModelDownloadError::InvalidDestination(_))
        ));
        assert!(!missing_dir.exists());
        assert!(worker.status().state(ModelKind::LightGbm).is_corrupted());
        assert!(
            ModelDownloadRequest::new(
                ModelKind::Llm,
                "v1",
                "https://example.invalid/llm",
                "abc",
                PathBuf::new(),
            )
            .is_err()
        );

        worker.shutdown().await
    }

    #[tokio::test]
    async fn duplicate_submission_is_rejected_while_inflight() -> Result<(), ModelDownloadError> {
        let dir = tempdir().map_err(|source| io_error(Path::new("tempdir"), source))?;
        let destination = dir.path().join("lightgbm.txt");
        let gate = Arc::new(Notify::new());
        let fetcher = Arc::new(GateFetcher {
            gate: Arc::clone(&gate),
        });
        let worker = ModelDownloadWorker::spawn(fetcher, 2)?;

        let first = worker.try_submit(request(destination.clone(), sha256_hex(b""))?)?;
        let duplicate = worker.try_submit(request(destination.clone(), sha256_hex(b""))?);
        assert!(matches!(
            duplicate,
            Err(ModelDownloadError::AlreadyInFlight {
                kind: ModelKind::LightGbm
            })
        ));

        gate.notify_one();
        let outcome = await_ticket(first).await?;
        assert_eq!(outcome.kind(), ModelKind::LightGbm);
        assert!(worker.status().state(ModelKind::LightGbm).is_ready());

        worker.shutdown().await
    }
}
