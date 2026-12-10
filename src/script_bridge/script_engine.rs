use bevy_ecs::prelude::*;
use rhai::{AST, Dynamic, Engine, Scope};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::{RwLock, mpsc, oneshot};
use tracing::{debug, info};

use crate::core::script_host_bridge::ScriptHostHandle;
use crate::script_bridge::api::{
    AiAPI, BaseAPI, CombatAPI, EntityAPI, ItemAPI, SkillAPI, WorldAPI,
};
use crate::script_bridge::context::{ScriptContext, ScriptContextManager};
use crate::script_bridge::script_cache::ScriptCache;
use crate::script_bridge::script_event_bridge::{
    ScriptEventBridgeHandle, register_event_functions,
};

pub struct ScriptEngine {
    engine: Arc<tokio::sync::RwLock<Engine>>,
    loaded_scripts: Arc<RwLock<HashMap<PathBuf, AST>>>,
    script_cache: Option<Arc<ScriptCache>>,
    base_api: BaseAPI,
    world_api: WorldAPI,
    entity_api: EntityAPI,
    item_api: ItemAPI,
    skill_api: SkillAPI,
    combat_api: CombatAPI,
    ai_api: AiAPI,
    context_manager: Arc<ScriptContextManager>,
    context: Option<Arc<ScriptContext>>,
    event_bridge_handle: Option<ScriptEventBridgeHandle>,
}

/// 送給腳本執行緒的熱替換／生命週期請求；僅包含 `Send` 資料，
/// Rhai `AST` 不跨執行緒。
enum ScriptReloadRequest {
    /// 編譯、備份、原子寫入並熱替換 AST。
    Install {
        absolute_path: PathBuf,
        source: String,
        backup: bool,
        respond: oneshot::Sender<Result<ScriptReloadOutcome, ScriptInstallError>>,
    },
    /// 讀取既有檔案、編譯並載入記憶體 AST（不寫入磁碟）。
    Activate {
        absolute_path: PathBuf,
        respond: oneshot::Sender<Result<ScriptReloadOutcome, ScriptInstallError>>,
    },
    /// 從 `loaded_scripts` 與 `ScriptCache` 卸載。
    Unload {
        absolute_path: PathBuf,
        respond: oneshot::Sender<Result<bool, String>>,
    },
}

/// 腳本熱替換成功後可安全回傳 Web 層的結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptReloadOutcome {
    /// 已寫入的絕對路徑。
    pub absolute_path: PathBuf,
    /// 舊版備份路徑；新腳本或未要求備份時為 `None`。
    pub backup_path: Option<PathBuf>,
    /// 純編譯耗時（毫秒），不含磁碟寫入時間。
    pub compile_time_ms: f64,
}

/// 腳本熱替換失敗原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptInstallError {
    /// 語法預編譯失敗（此時尚未觸碰磁碟或舊版 AST）。
    #[error("腳本語法錯誤（第 {line} 行，第 {column} 欄）：{message}")]
    Compile {
        /// 1-based 行號。
        line: usize,
        /// 1-based 欄號。
        column: usize,
        /// 錯誤摘要。
        message: String,
    },

    /// 備份、暫存寫入或原子替換失敗。
    #[error("腳本寫入失敗：{0}")]
    Io(String),
}

impl ScriptInstallError {
    /// 由 [`rhai::ParseError`] 擷取精準位置與錯誤摘要。
    fn from_parse_error(error: &rhai::ParseError) -> Self {
        let position = error.position();
        Self::Compile {
            line: position.line().map_or(0, |line| line),
            column: position.position().map_or(0, |column| column),
            message: error.err_type().to_string(),
        }
    }
}

/// 可跨執行緒共享的腳本熱替換 Handle。
///
/// Rhai `Engine`／`AST`／`ScriptCache` 皆含非 `Send` 的內部結構，因此本 Handle
/// 只保存有界通道發送端；真正的編譯與 AST 熱替換發生在建立引擎的同一執行緒
/// （必須位於 Tokio `LocalSet` 內）。
#[derive(Clone)]
pub struct ScriptReloadHandle {
    sender: mpsc::Sender<ScriptReloadRequest>,
}

impl ScriptReloadHandle {
    /// 在目前 `LocalSet` 啟動熱替換工作任務。
    pub fn spawn_local(engine: Arc<ScriptEngine>, cache: Option<Arc<ScriptCache>>) -> Self {
        let (sender, mut receiver) = mpsc::channel::<ScriptReloadRequest>(SCRIPT_RELOAD_CAPACITY);

        tokio::task::spawn_local(async move {
            while let Some(request) = receiver.recv().await {
                match request {
                    ScriptReloadRequest::Install {
                        absolute_path,
                        source,
                        backup,
                        respond,
                    } => {
                        let result = engine.install_source(&absolute_path, &source, backup).await;
                        if respond.send(result).is_err() {
                            debug!("腳本熱替換呼叫端已結束，丟棄結果");
                        }
                    }
                    ScriptReloadRequest::Activate {
                        absolute_path,
                        respond,
                    } => {
                        let result = engine.activate_source(&absolute_path).await;
                        if respond.send(result).is_err() {
                            debug!("腳本啟用呼叫端已結束，丟棄結果");
                        }
                    }
                    ScriptReloadRequest::Unload {
                        absolute_path,
                        respond,
                    } => {
                        let result = engine.unload_source(&absolute_path).await;
                        if respond.send(result).is_err() {
                            debug!("腳本卸載呼叫端已結束，丟棄結果");
                        }
                    }
                }
            }
        });

        Self { sender }
    }

    /// 要求腳本執行緒編譯、備份、原子寫入並熱替換 AST。
    pub async fn install(
        &self,
        absolute_path: impl Into<PathBuf>,
        source: String,
        backup: bool,
    ) -> Result<ScriptReloadOutcome, ScriptInstallError> {
        let (respond, receiver) = oneshot::channel();
        self.sender
            .send(ScriptReloadRequest::Install {
                absolute_path: absolute_path.into(),
                source,
                backup,
                respond,
            })
            .await
            .map_err(|_| ScriptInstallError::Io("腳本熱替換工作任務已停止".to_string()))?;

        receiver
            .await
            .map_err(|_| ScriptInstallError::Io("腳本熱替換工作任務未回覆".to_string()))?
    }

    /// 要求腳本執行緒讀取既有檔案、編譯並載入記憶體 AST（不寫入磁碟）。
    pub async fn activate(
        &self,
        absolute_path: impl Into<PathBuf>,
    ) -> Result<ScriptReloadOutcome, ScriptInstallError> {
        let (respond, receiver) = oneshot::channel();
        self.sender
            .send(ScriptReloadRequest::Activate {
                absolute_path: absolute_path.into(),
                respond,
            })
            .await
            .map_err(|_| ScriptInstallError::Io("腳本啟用工作任務已停止".to_string()))?;

        receiver
            .await
            .map_err(|_| ScriptInstallError::Io("腳本啟用工作任務未回覆".to_string()))?
    }

    /// 要求腳本執行緒從 `loaded_scripts` 與 `ScriptCache` 卸載指定腳本。
    ///
    /// 回傳是否有實際移除任何已載入 AST；腳本原本未載入時為 `Ok(false)`。
    pub async fn unload(&self, absolute_path: impl Into<PathBuf>) -> Result<bool, String> {
        let (respond, receiver) = oneshot::channel();
        self.sender
            .send(ScriptReloadRequest::Unload {
                absolute_path: absolute_path.into(),
                respond,
            })
            .await
            .map_err(|_| "腳本卸載工作任務已停止".to_string())?;

        receiver
            .await
            .map_err(|_| "腳本卸載工作任務未回覆".to_string())?
    }
}

impl ScriptEngine {
    pub fn new() -> Self {
        let mut engine = Engine::new();

        // Rhai 的預設深度上限會隨建置型態改變（Debug: 32/16、Release: 64/32），
        // 導致同一份系統腳本在 Debug 下編譯失敗；此處固定為 Release 上限以統一組態。
        engine.set_max_expr_depths(64, 32);

        let base_api = BaseAPI::new();
        let world_api = WorldAPI::new();
        let entity_api = EntityAPI::new();
        let item_api = ItemAPI::new();
        let skill_api = SkillAPI::new();
        let combat_api = CombatAPI::new();
        let ai_api = AiAPI::new();

        base_api.register(&mut engine);
        world_api.register(&mut engine);
        entity_api.register(&mut engine);
        item_api.register(&mut engine);
        skill_api.register(&mut engine);
        combat_api.register(&mut engine);
        ai_api.register(&mut engine);

        Self {
            engine: Arc::new(tokio::sync::RwLock::new(engine)),
            loaded_scripts: Arc::new(RwLock::new(HashMap::new())),
            script_cache: None,
            base_api,
            world_api,
            entity_api,
            item_api,
            skill_api,
            combat_api,
            ai_api,
            context_manager: Arc::new(ScriptContextManager::new()),
            context: None,
            event_bridge_handle: None,
        }
    }

    pub fn with_script_host(mut self, host: ScriptHostHandle) -> Self {
        self.world_api = self.world_api.clone().with_script_host(host.clone());
        self.entity_api = self.entity_api.clone().with_script_host(host.clone());
        self.item_api = self.item_api.clone().with_script_host(host.clone());
        self.skill_api = self.skill_api.clone().with_script_host(host.clone());
        self.combat_api = self.combat_api.clone().with_script_host(host.clone());
        crate::core::script_host_bridge::set_script_host(host);
        self
    }

    pub fn with_event_bridge(mut self, bridge_handle: ScriptEventBridgeHandle) -> Self {
        if let Ok(mut engine) = self.engine.try_write() {
            register_event_functions(&mut engine, bridge_handle.clone());
        } else {
            let mut engine = Engine::new();
            self.base_api.register(&mut engine);
            self.world_api.register(&mut engine);
            self.entity_api.register(&mut engine);
            self.item_api.register(&mut engine);
            self.skill_api.register(&mut engine);
            self.combat_api.register(&mut engine);
            self.ai_api.register(&mut engine);
            register_event_functions(&mut engine, bridge_handle.clone());
            self.engine = Arc::new(tokio::sync::RwLock::new(engine));
        }
        self.event_bridge_handle = Some(bridge_handle);
        self
    }

    pub fn with_script_cache(mut self, cache: Arc<ScriptCache>) -> Self {
        self.script_cache = Some(cache);
        self
    }

    /// 編譯、備份、原子寫入並熱替換記憶體中的 AST。
    ///
    /// 執行順序確保失敗時不破壞現況：
    /// 1. 先以目前引擎設定編譯；語法錯誤時直接回傳，完全不碰磁碟與舊 AST。
    /// 2. 需要時先將舊版備份為 `<name>.rhai.bak`。
    /// 3. 於 `spawn_blocking` 寫入同目錄暫存檔，`sync_all` 後原子 `rename`。
    /// 4. 寫入成功後才更新 [`ScriptCache`] 與 `loaded_scripts`。
    pub async fn install_source(
        &self,
        absolute_path: &Path,
        source: &str,
        backup: bool,
    ) -> Result<ScriptReloadOutcome, ScriptInstallError> {
        let compile_started = Instant::now();
        let ast = {
            let engine = self.engine.read().await;
            engine
                .compile(source)
                .map_err(|error| ScriptInstallError::from_parse_error(&error))?
        };
        let compile_time = compile_started.elapsed();

        let write_path = absolute_path.to_path_buf();
        let write_source = source.to_string();
        let backup_path = tokio::task::spawn_blocking(move || {
            write_script_atomically(&write_path, &write_source, backup)
        })
        .await
        .map_err(|error| ScriptInstallError::Io(format!("腳本寫入任務失敗：{error}")))??;

        if let Some(cache) = &self.script_cache {
            cache
                .replace_precompiled(
                    absolute_path,
                    source,
                    ast.clone(),
                    u64::try_from(compile_time.as_nanos()).unwrap_or(u64::MAX),
                )
                .await;
        }

        // 同一實體檔案可能以不同字面路徑載入（例如相對路徑、未解析符號連結的
        // `/var/...` 與 canonical 的 `/private/var/...`），因此需以 canonical
        // 路徑比對，確保所有指向該檔案的既有 AST 都被替換，而非新增孤兒條目。
        let matched_keys = self.matching_loaded_keys(absolute_path).await;
        let mut scripts = self.loaded_scripts.write().await;
        if matched_keys.is_empty() {
            scripts.insert(absolute_path.to_path_buf(), ast);
        } else {
            for key in matched_keys {
                scripts.insert(key, ast.clone());
            }
        }
        drop(scripts);

        info!(
            "腳本已熱替換: {} (編譯時間: {}ms, 備份: {})",
            absolute_path.display(),
            compile_time.as_millis(),
            backup_path.as_ref().map_or("無", |path| path
                .to_str()
                .map_or("<非 UTF-8>", |value| value))
        );

        Ok(ScriptReloadOutcome {
            absolute_path: absolute_path.to_path_buf(),
            backup_path,
            compile_time_ms: compile_time.as_secs_f64() * 1000.0,
        })
    }

    /// 讀取既有檔案、編譯並載入記憶體中的 AST，但不修改磁碟內容。
    ///
    /// 供 Web 後台「重新啟用停用腳本」使用：語法錯誤時回傳結構化診斷，
    /// 且不會影響其他已載入腳本；成功後同步更新 [`ScriptCache`] 與
    /// `loaded_scripts`。
    pub async fn activate_source(
        &self,
        absolute_path: &Path,
    ) -> Result<ScriptReloadOutcome, ScriptInstallError> {
        let source = tokio::fs::read_to_string(absolute_path)
            .await
            .map_err(|error| {
                ScriptInstallError::Io(format!("讀取腳本失敗 {}：{error}", absolute_path.display()))
            })?;

        let compile_started = Instant::now();
        let ast = {
            let engine = self.engine.read().await;
            engine
                .compile(&source)
                .map_err(|error| ScriptInstallError::from_parse_error(&error))?
        };
        let compile_time = compile_started.elapsed();

        if let Some(cache) = &self.script_cache {
            cache
                .replace_precompiled(
                    absolute_path,
                    &source,
                    ast.clone(),
                    u64::try_from(compile_time.as_nanos()).unwrap_or(u64::MAX),
                )
                .await;
        }

        let matched_keys = self.matching_loaded_keys(absolute_path).await;
        let mut scripts = self.loaded_scripts.write().await;
        if matched_keys.is_empty() {
            scripts.insert(absolute_path.to_path_buf(), ast);
        } else {
            for key in matched_keys {
                scripts.insert(key, ast.clone());
            }
        }
        drop(scripts);

        info!(
            "腳本已啟用: {} (編譯時間: {}ms)",
            absolute_path.display(),
            compile_time.as_millis()
        );

        Ok(ScriptReloadOutcome {
            absolute_path: absolute_path.to_path_buf(),
            backup_path: None,
            compile_time_ms: compile_time.as_secs_f64() * 1000.0,
        })
    }

    /// 收集所有指向同一實體檔案的 `loaded_scripts` 鍵。
    async fn matching_loaded_keys(&self, absolute_path: &Path) -> Vec<PathBuf> {
        let existing_keys: Vec<PathBuf> = {
            let scripts = self.loaded_scripts.read().await;
            scripts.keys().cloned().collect()
        };
        let canonical_target = tokio::fs::canonicalize(absolute_path).await.ok();
        let mut matched_keys = Vec::new();

        for key in existing_keys {
            if key == absolute_path {
                matched_keys.push(key);
                continue;
            }
            let Some(target) = canonical_target.as_ref() else {
                continue;
            };
            if tokio::fs::canonicalize(&key)
                .await
                .is_ok_and(|key_canonical| &key_canonical == target)
            {
                matched_keys.push(key);
            }
        }

        matched_keys
    }

    pub async fn load_script(&self, path: &Path) -> Result<(), String> {
        let start_time = Instant::now();
        let script_content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| format!("無法讀取腳本文件 {}: {}", path.display(), e))?;

        let ast = if let Some(cache) = &self.script_cache {
            let hash = ScriptCache::calculate_hash(&script_content);

            if let Some(cached_ast) = cache.get(path, hash).await {
                debug!("使用緩存的腳本 AST: {}", path.display());
                cached_ast
            } else {
                let compile_start = Instant::now();
                let engine = self.engine.read().await;
                let ast = engine
                    .compile(&script_content)
                    .map_err(|e| format!("編譯腳本 {} 失敗: {}", path.display(), e))?;
                let compile_time = compile_start.elapsed();

                cache
                    .put(
                        path,
                        &script_content,
                        ast.clone(),
                        compile_time.as_nanos() as u64,
                    )
                    .await;
                ast
            }
        } else {
            let engine = self.engine.read().await;
            engine
                .compile(&script_content)
                .map_err(|e| format!("編譯腳本 {} 失敗: {}", path.display(), e))?
        };

        let mut scripts = self.loaded_scripts.write().await;
        scripts.insert(path.to_path_buf(), ast);

        let total_time = start_time.elapsed();
        info!(
            "腳本已加載: {} (時間: {}ms)",
            path.display(),
            total_time.as_millis()
        );
        Ok(())
    }

    pub async fn reload_script(&self, path: &Path) -> Result<(), String> {
        self.load_script(path).await
    }

    pub async fn unload_script(&self, path: &Path) -> Result<(), String> {
        if self.unload_source(path).await? {
            Ok(())
        } else {
            Err(format!("腳本未找到: {}", path.display()))
        }
    }

    /// 從 `loaded_scripts` 與 [`ScriptCache`] 卸載指定腳本。
    ///
    /// 以 canonical 路徑比對所有指向同一實體檔案的鍵，避免同一腳本以不同
    /// 字面路徑載入時殘留孤兒 AST。回傳是否有實際移除任何已載入項目。
    pub async fn unload_source(&self, absolute_path: &Path) -> Result<bool, String> {
        let matched_keys = self.matching_loaded_keys(absolute_path).await;
        let removed = {
            let mut scripts = self.loaded_scripts.write().await;
            let mut removed = 0usize;
            for key in &matched_keys {
                if scripts.remove(key).is_some() {
                    removed += 1;
                }
            }
            removed
        };

        if let Some(cache) = &self.script_cache {
            for key in &matched_keys {
                cache.remove(key).await;
            }
            cache.remove(absolute_path).await;
        }

        if removed > 0 {
            info!("🗑️ 腳本已卸載: {}", absolute_path.display());
        }

        Ok(removed > 0)
    }

    pub async fn execute_script(
        &self,
        path: &Path,
        scope: &mut Scope<'_>,
    ) -> Result<Dynamic, String> {
        let scripts = self.loaded_scripts.read().await;
        let ast = scripts
            .get(path)
            .ok_or_else(|| format!("腳本未加載: {}", path.display()))?;

        let engine = self.engine.read().await;
        engine
            .eval_ast_with_scope(scope, ast)
            .map_err(|e| format!("執行腳本 {} 失敗: {}", path.display(), e))
    }

    pub async fn execute_raw(
        &self,
        script: &str,
        scope: &mut Scope<'_>,
    ) -> Result<Dynamic, String> {
        let engine = self.engine.read().await;
        engine
            .eval_with_scope::<Dynamic>(scope, script)
            .map_err(|e| format!("執行原始腳本失敗: {}", e))
    }

    pub async fn get_loaded_scripts(&self) -> Vec<PathBuf> {
        let scripts = self.loaded_scripts.read().await;
        scripts.keys().cloned().collect()
    }

    pub fn engine_arc(&self) -> Arc<tokio::sync::RwLock<Engine>> {
        Arc::clone(&self.engine)
    }

    pub fn base_api(&self) -> &BaseAPI {
        &self.base_api
    }

    pub fn world_api(&self) -> &WorldAPI {
        &self.world_api
    }

    pub fn entity_api(&self) -> &EntityAPI {
        &self.entity_api
    }

    pub fn item_api(&self) -> &ItemAPI {
        &self.item_api
    }

    pub fn skill_api(&self) -> &SkillAPI {
        &self.skill_api
    }

    pub fn combat_api(&self) -> &CombatAPI {
        &self.combat_api
    }

    pub fn ai_api(&self) -> &AiAPI {
        &self.ai_api
    }

    pub fn context_manager(&self) -> &Arc<ScriptContextManager> {
        &self.context_manager
    }

    pub fn event_bridge_handle(&self) -> Option<&ScriptEventBridgeHandle> {
        self.event_bridge_handle.as_ref()
    }
}

/// 熱替換請求通道容量；有界以避免大量寫入請求耗盡記憶體。
const SCRIPT_RELOAD_CAPACITY: usize = 32;

/// 同目錄暫存檔的單調計數器，避免併發寫入時檔名碰撞。
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 舊版備份檔名：`<name>.rhai` → `<name>.rhai.bak`。
fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

/// 於同目錄建立暫存檔、寫入並 `sync_all`，最後以 `rename` 原子替換目標。
///
/// 必須在阻塞執行緒（`spawn_blocking`）呼叫；`backup` 為 `true` 且目標存在時，
/// 會先複製上一版為 `.bak`。任何失敗都會清理暫存檔並保留原檔。
fn write_script_atomically(
    path: &Path,
    source: &str,
    backup: bool,
) -> Result<Option<PathBuf>, ScriptInstallError> {
    use std::io::Write;

    let parent = path
        .parent()
        .ok_or_else(|| ScriptInstallError::Io(format!("腳本路徑缺少父目錄：{}", path.display())))?;
    std::fs::create_dir_all(parent).map_err(|error| {
        ScriptInstallError::Io(format!("建立腳本目錄失敗 {}：{error}", parent.display()))
    })?;

    let backup_path = if backup && path.exists() {
        let backup_path = backup_path_for(path);
        std::fs::copy(path, &backup_path).map_err(|error| {
            ScriptInstallError::Io(format!(
                "備份舊版腳本失敗 {}：{error}",
                backup_path.display()
            ))
        })?;
        Some(backup_path)
    } else {
        None
    };

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            ScriptInstallError::Io(format!("腳本檔名不是有效 UTF-8：{}", path.display()))
        })?;
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".{file_name}.tmp-{}-{counter}", std::process::id()));

    let mut file = std::fs::File::create(&temp_path).map_err(|error| {
        ScriptInstallError::Io(format!("建立暫存腳本失敗 {}：{error}", temp_path.display()))
    })?;

    if let Err(error) = file
        .write_all(source.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&temp_path);
        return Err(ScriptInstallError::Io(format!(
            "寫入暫存腳本失敗 {}：{error}",
            temp_path.display()
        )));
    }
    drop(file);

    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(ScriptInstallError::Io(format!(
            "原子替換腳本失敗 {}：{error}",
            path.display()
        )));
    }

    Ok(backup_path)
}

impl Default for ScriptEngine {
    fn default() -> Self {
        Self::new()
    }
}
