use super::ScriptEngine;
use super::script_registry::{ScriptRegistry, is_script_file_name};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{error, info, warn};

/// 背景腳本監視器 - 真正的後台任務
pub struct BackgroundScriptWatcher {
    script_dir: PathBuf,
    engine: Arc<ScriptEngine>,
    watcher: RecommendedWatcher,
    event_tx: mpsc::Sender<ScriptWatcherEvent>,
    registry: Option<Arc<ScriptRegistry>>,
}

/// 腳本監視器事件
#[derive(Debug)]
pub enum ScriptWatcherEvent {
    FileChanged(PathBuf),
    FileRemoved(PathBuf),
    FileError(PathBuf, String),
}

impl BackgroundScriptWatcher {
    /// 創建新的背景腳本監視器
    pub async fn new(script_dir: &Path, engine: Arc<ScriptEngine>) -> Result<Self, String> {
        // 確保腳本目錄存在
        if !script_dir.exists()
            && let Err(e) = tokio::fs::create_dir_all(script_dir).await
        {
            return Err(format!("無法創建腳本目錄 {}: {}", script_dir.display(), e));
        }

        // 創建事件通道
        let (event_tx, _event_rx) = mpsc::channel(100);

        // 創建文件監視器
        let (watcher_tx, _watcher_rx) = mpsc::channel(100);
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                if let Err(e) = watcher_tx.try_send(res) {
                    warn!("無法發送文件監視事件（通道已滿或關閉）: {}", e);
                }
            },
            notify::Config::default(),
        )
        .map_err(|e| format!("無法創建文件監視器: {}", e))?;

        // 監視腳本目錄
        watcher
            .watch(script_dir, RecursiveMode::Recursive)
            .map_err(|e| format!("無法監視目錄 {}: {}", script_dir.display(), e))?;

        Ok(Self {
            script_dir: script_dir.to_path_buf(),
            engine,
            watcher,
            event_tx,
            registry: None,
        })
    }

    /// 掛載腳本註冊表：初始載入與熱重載時同步更新載入狀態。
    pub fn with_registry(mut self, registry: Arc<ScriptRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// 熱重載後同步註冊表狀態（未掛載註冊表時為空操作）。
    async fn sync_registry(&self, path: &Path) {
        if let Some(registry) = &self.registry {
            let _ = registry.refresh(path).await;
        }
    }

    /// 加載初始腳本
    pub async fn load_initial_scripts(&mut self) -> Result<(), String> {
        info!("📦 開始加載初始腳本...");

        // 獲取所有腳本文件
        let mut script_files = Vec::new();
        let mut entries = tokio::fs::read_dir(&self.script_dir)
            .await
            .map_err(|e| format!("無法讀取腳本目錄: {}", e))?;

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("無法讀取目錄條目: {}", e))?
        {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "rhai") {
                script_files.push(path);
            }
        }

        info!("📊 找到 {} 個腳本文件", script_files.len());

        // 分批加載腳本（避免一次性加載所有腳本）
        const BATCH_SIZE: usize = 5;
        for (i, batch) in script_files.chunks(BATCH_SIZE).enumerate() {
            info!("📦 加載批次 {} ({} 個文件)", i + 1, batch.len());

            for script_path in batch {
                match self.load_script_file(script_path).await {
                    Ok(_) => {
                        info!("✅ 加載成功: {}", script_path.display());
                        let _ = self
                            .event_tx
                            .send(ScriptWatcherEvent::FileChanged(script_path.clone()))
                            .await;
                    }
                    Err(e) => {
                        error!("❌ 加載失敗: {} - {}", script_path.display(), e);
                        let _ = self
                            .event_tx
                            .send(ScriptWatcherEvent::FileError(script_path.clone(), e))
                            .await;
                    }
                }

                // 無論成功或編譯失敗，皆同步註冊表狀態（含 SHA256）。
                self.sync_registry(script_path).await;
            }

            // 批次間延遲，避免一次性加載所有腳本
            if i < script_files.len() / BATCH_SIZE {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }

        info!("🎉 初始腳本加載完成");
        Ok(())
    }

    /// 加載單個腳本文件
    async fn load_script_file(&self, path: &Path) -> Result<(), String> {
        // 使用 ScriptEngine 加載腳本（它會自己讀取文件內容）
        self.engine
            .load_script(path)
            .await
            .map_err(|e| format!("無法加載腳本 {}: {}", path.display(), e))?;

        Ok(())
    }

    /// 啟動監視器（在後台運行）
    pub async fn start(mut self) -> Result<(), String> {
        info!("🚀 啟動背景腳本監視器");

        // 創建事件處理通道
        let (watcher_tx, mut watcher_rx) = mpsc::channel(100);

        // 重新配置監視器以使用異步通道
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                if let Err(e) = watcher_tx.try_send(res) {
                    warn!("無法發送文件監視事件（通道已滿或關閉）: {}", e);
                }
            },
            notify::Config::default(),
        )
        .map_err(|e| format!("無法創建文件監視器: {}", e))?;

        // 重新監視目錄
        watcher
            .watch(&self.script_dir, RecursiveMode::Recursive)
            .map_err(|e| format!("無法監視目錄 {}: {}", self.script_dir.display(), e))?;

        self.watcher = watcher;

        // 只捕捉必要的欄位，避免整個 `BackgroundScriptWatcher`（含 Rhai Engine）被搬入
        // `tokio::spawn` 而破壞 `Send` 約束。
        let event_tx = self.event_tx.clone();
        let registry = self.registry.clone();

        // 啟動後台任務
        tokio::spawn(async move {
            while let Some(res) = watcher_rx.recv().await {
                match res {
                    Ok(event) => match event.kind {
                        notify::EventKind::Create(_) | notify::EventKind::Modify(_) => {
                            for path in event.paths {
                                if is_registry_script_path(&path) {
                                    info!("📝 腳本文件變更: {}", path.display());
                                    let _ = event_tx
                                        .send(ScriptWatcherEvent::FileChanged(path.clone()))
                                        .await;
                                    if let Some(registry) = &registry {
                                        let _ = registry.refresh(&path).await;
                                    }
                                }
                            }
                        }
                        notify::EventKind::Remove(_) => {
                            for path in event.paths {
                                if is_registry_script_path(&path) {
                                    info!("🗑️  腳本文件刪除: {}", path.display());
                                    let _ = event_tx
                                        .send(ScriptWatcherEvent::FileRemoved(path.clone()))
                                        .await;
                                    if let Some(registry) = &registry {
                                        let _ = registry.remove(&path).await;
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    Err(e) => {
                        error!("❌ 文件監視錯誤: {}", e);
                    }
                }
            }
        });

        info!("✅ 背景腳本監視器已啟動");
        Ok(())
    }
}

/// 判定路徑是否為註冊表管理的腳本檔（含 `.rhai.disabled`）。
fn is_registry_script_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_script_file_name)
}

/// 創建背景腳本監視器
pub async fn create_background_script_watcher(
    script_dir: &Path,
    engine: Arc<ScriptEngine>,
) -> Result<BackgroundScriptWatcher, String> {
    BackgroundScriptWatcher::new(script_dir, engine).await
}
