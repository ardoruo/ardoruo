use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tracing::{error, info, warn};

use super::script_engine::ScriptEngine;

#[derive(Debug)]
pub enum ScriptWatcherCommand {
    Start,
    Stop,
    ReloadScript(PathBuf),
    UnloadScript(PathBuf),
    LoadInitialScripts,
}

#[derive(Debug, Clone)]
pub enum ScriptWatcherEvent {
    FileChanged(PathBuf),
    FileRemoved(PathBuf),
    InitialScriptsLoaded,
    Error(String),
}

pub struct ScriptWatcher {
    script_dir: PathBuf,
    engine: Arc<ScriptEngine>,
    watcher: RecommendedWatcher,
    event_rx: mpsc::Receiver<notify::Result<Event>>,
    command_rx: mpsc::Receiver<ScriptWatcherCommand>,
    event_tx: broadcast::Sender<ScriptWatcherEvent>,
}

impl ScriptWatcher {
    pub async fn new(
        script_dir: &Path,
        engine: Arc<ScriptEngine>,
        command_rx: mpsc::Receiver<ScriptWatcherCommand>,
        event_tx: broadcast::Sender<ScriptWatcherEvent>,
    ) -> Result<Self, String> {
        if !script_dir.exists() {
            tokio::fs::create_dir_all(script_dir)
                .await
                .map_err(|e| format!("創建腳本目錄失敗: {}", e))?;
        }

        let (file_event_tx, event_rx) = mpsc::channel(100);
        let mut watcher = notify::recommended_watcher(move |res| {
            let tx = file_event_tx.clone();
            if let Err(e) = tx.try_send(res) {
                warn!("發送文件監視事件失敗（通道已滿或關閉）: {}", e);
            }
        })
        .map_err(|e| format!("創建文件監視器失敗: {}", e))?;

        watcher
            .watch(script_dir, RecursiveMode::Recursive)
            .map_err(|e| format!("監視目錄失敗: {}", e))?;

        info!("👀 開始監視腳本目錄: {}", script_dir.display());

        Ok(Self {
            script_dir: script_dir.to_path_buf(),
            engine,
            watcher,
            event_rx,
            command_rx,
            event_tx,
        })
    }

    pub async fn start(&mut self) {
        info!("🚀 腳本監視器啟動");

        loop {
            tokio::select! {
                Some(event) = self.event_rx.recv() => {
                    match event {
                        Ok(event) => self.handle_event(event).await,
                        Err(e) => error!("文件監視錯誤: {}", e),
                    }
                }
                Some(command) = self.command_rx.recv() => {
                    let should_stop = self.handle_command(command).await;
                    if should_stop {
                        info!("🛑 腳本監視器已優雅停止");
                        break;
                    }
                }
                else => break,
            }
        }
    }

    async fn handle_command(&mut self, command: ScriptWatcherCommand) -> bool {
        match command {
            ScriptWatcherCommand::Start => {
                info!("收到啟動命令");
                false
            }
            ScriptWatcherCommand::Stop => {
                info!("收到停止命令，準備退出監視迴圈");
                true
            }
            ScriptWatcherCommand::ReloadScript(path) => {
                info!("收到重載腳本命令: {}", path.display());
                self.handle_script_change(&path).await;
                false
            }
            ScriptWatcherCommand::UnloadScript(path) => {
                info!("收到卸載腳本命令: {}", path.display());
                self.handle_script_removal(&path).await;
                false
            }
            ScriptWatcherCommand::LoadInitialScripts => {
                info!("收到加載初始腳本命令");
                if let Err(e) = self.load_initial_scripts().await {
                    let _ = self.event_tx.send(ScriptWatcherEvent::Error(e));
                } else {
                    let _ = self.event_tx.send(ScriptWatcherEvent::InitialScriptsLoaded);
                }
                false
            }
        }
    }

    async fn handle_event(&self, event: Event) {
        match event.kind {
            EventKind::Create(_) | EventKind::Modify(_) => {
                for path in event.paths {
                    if self.is_script_file(&path) {
                        info!("📝 檢測到腳本變更: {}", path.display());
                        let _ = self
                            .event_tx
                            .send(ScriptWatcherEvent::FileChanged(path.clone()));
                        self.handle_script_change(&path).await;
                    }
                }
            }
            EventKind::Remove(_) => {
                for path in event.paths {
                    if self.is_script_file(&path) {
                        info!("🗑️ 檢測到腳本刪除: {}", path.display());
                        let _ = self
                            .event_tx
                            .send(ScriptWatcherEvent::FileRemoved(path.clone()));
                        self.handle_script_removal(&path).await;
                    }
                }
            }
            _ => {}
        }
    }

    fn is_script_file(&self, path: &Path) -> bool {
        path.extension()
            .map(|ext| ext == "rhai" || ext == "rh")
            .unwrap_or(false)
    }

    async fn handle_script_change(&self, path: &Path) {
        match self.engine.reload_script(path).await {
            Ok(_) => info!("✅ 腳本熱重載成功: {}", path.display()),
            Err(e) => error!("❌ 腳本熱重載失敗 {}: {}", path.display(), e),
        }
    }

    async fn handle_script_removal(&self, path: &Path) {
        match self.engine.unload_script(path).await {
            Ok(_) => info!("✅ 腳本卸載成功: {}", path.display()),
            Err(e) => warn!("⚠️ 腳本卸載失敗 {}: {}", path.display(), e),
        }
    }

    pub async fn load_initial_scripts(&self) -> Result<(), String> {
        info!(
            "📂 開始遞迴加載初始腳本，目錄: {}",
            self.script_dir.display()
        );

        // 以顯式工作堆疊遞迴收集所有子目錄中的腳本文件路徑
        let mut script_paths = Vec::new();
        let mut pending_dirs = vec![self.script_dir.clone()];

        while let Some(dir) = pending_dirs.pop() {
            let mut entries = tokio::fs::read_dir(&dir)
                .await
                .map_err(|e| format!("讀取腳本目錄 {} 失敗: {}", dir.display(), e))?;

            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| format!("讀取目錄條目失敗: {}", e))?
            {
                let path = entry.path();
                if path.is_dir() {
                    pending_dirs.push(path);
                } else if self.is_script_file(&path) {
                    script_paths.push(path);
                }
            }
        }
        script_paths.sort();

        info!("📊 找到 {} 個腳本文件", script_paths.len());

        // 分批加載：每批5個文件，批次間延遲100ms
        const BATCH_SIZE: usize = 5;
        const BATCH_DELAY_MS: u64 = 100;

        for (i, batch) in script_paths.chunks(BATCH_SIZE).enumerate() {
            info!(
                "📦 加載批次 {}/{} ({} 個文件)",
                i + 1,
                script_paths.len().div_ceil(BATCH_SIZE),
                batch.len()
            );

            // 為每個批次設置超時（30秒）
            let batch_result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                let mut results = Vec::new();
                for path in batch {
                    let result = self.engine.load_script(path).await;
                    results.push((path.clone(), result));
                }
                results
            })
            .await;

            match batch_result {
                Ok(results) => {
                    for (path, result) in results {
                        match result {
                            Ok(_) => {
                                info!("✅ 加載成功: {}", path.display());
                                let _ = self
                                    .event_tx
                                    .send(ScriptWatcherEvent::FileChanged(path.clone()));
                            }
                            Err(e) => {
                                error!("❌ 加載失敗 {}: {}", path.display(), e);
                                // 繼續加載其他文件，不中斷整個過程
                            }
                        }
                    }
                }
                Err(_) => {
                    error!("⏰ 批次 {} 加載超時 (30秒)", i + 1);
                    // 繼續下一批次，不中斷整個過程
                }
            }

            // 批次間延遲，避免過度佔用資源
            if i < script_paths.len() / BATCH_SIZE {
                tokio::time::sleep(std::time::Duration::from_millis(BATCH_DELAY_MS)).await;
            }
        }

        info!("🎉 初始腳本加載完成，總計 {} 個文件", script_paths.len());
        Ok(())
    }

    pub fn script_dir(&self) -> &Path {
        &self.script_dir
    }
}

impl Clone for ScriptWatcherHandle {
    fn clone(&self) -> Self {
        Self {
            command_tx: self.command_tx.clone(),
            event_rx: self.event_rx.resubscribe(),
        }
    }
}

pub struct ScriptWatcherHandle {
    pub command_tx: mpsc::Sender<ScriptWatcherCommand>,
    pub event_rx: broadcast::Receiver<ScriptWatcherEvent>,
}

impl ScriptWatcherHandle {
    pub async fn load_initial_scripts(&mut self) -> Result<(), String> {
        self.command_tx
            .send(ScriptWatcherCommand::LoadInitialScripts)
            .await
            .map_err(|e| format!("發送加載初始腳本命令失敗: {}", e))?;

        loop {
            match self.event_rx.recv().await {
                Ok(ScriptWatcherEvent::InitialScriptsLoaded) => return Ok(()),
                Ok(ScriptWatcherEvent::Error(e)) => return Err(e),
                Ok(ScriptWatcherEvent::FileChanged(_)) | Ok(ScriptWatcherEvent::FileRemoved(_)) => {
                    continue;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => return Err(format!("接收事件失敗: {}", e)),
            }
        }
    }

    pub async fn stop(&self) -> Result<(), String> {
        self.command_tx
            .send(ScriptWatcherCommand::Stop)
            .await
            .map_err(|e| format!("發送停止監視器命令失敗: {}", e))
    }

    pub async fn reload_script(&self, path: PathBuf) -> Result<(), String> {
        self.command_tx
            .send(ScriptWatcherCommand::ReloadScript(path))
            .await
            .map_err(|e| format!("發送重載腳本命令失敗: {}", e))
    }

    pub async fn unload_script(&self, path: PathBuf) -> Result<(), String> {
        self.command_tx
            .send(ScriptWatcherCommand::UnloadScript(path))
            .await
            .map_err(|e| format!("發送卸載腳本命令失敗: {}", e))
    }
}

pub async fn create_script_watcher(
    script_dir: &Path,
    engine: Arc<ScriptEngine>,
) -> Result<(ScriptWatcher, ScriptWatcherHandle), String> {
    let (command_tx, command_rx) = mpsc::channel(100);
    let (event_tx, event_rx) = broadcast::channel(100);

    let watcher = ScriptWatcher::new(script_dir, engine, command_rx, event_tx).await?;

    let handle = ScriptWatcherHandle {
        command_tx,
        event_rx,
    };

    Ok((watcher, handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_script_watcher_recursive_load_and_graceful_stop() {
        let temp_dir = tempfile::tempdir().unwrap();
        let sub_dir = temp_dir.path().join("quests");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let script_path = sub_dir.join("hello.rhai");
        std::fs::write(&script_path, "let x = 1 + 2; x").unwrap();

        let engine = Arc::new(ScriptEngine::new());
        let (mut watcher, mut handle) = create_script_watcher(temp_dir.path(), Arc::clone(&engine))
            .await
            .unwrap();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let task = tokio::task::spawn_local(async move {
                    watcher.start().await;
                });

                handle.load_initial_scripts().await.unwrap();
                let loaded = engine.get_loaded_scripts().await;
                assert!(loaded.contains(&script_path));

                handle.stop().await.unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(1), task)
                    .await
                    .expect("ScriptWatcher 應在 1 秒內優雅退出")
                    .unwrap();
            })
            .await;
    }
}
