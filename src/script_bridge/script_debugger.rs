use rhai::Scope;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

use super::script_engine::ScriptEngine;

pub struct ScriptDebugger {
    engine: Arc<ScriptEngine>,
    breakpoints: Arc<RwLock<HashMap<PathBuf, Vec<u32>>>>,
    execution_log: Arc<RwLock<Vec<String>>>,
    max_log_size: usize,
}

impl ScriptDebugger {
    pub fn new(engine: Arc<ScriptEngine>) -> Self {
        Self {
            engine,
            breakpoints: Arc::new(RwLock::new(HashMap::new())),
            execution_log: Arc::new(RwLock::new(Vec::new())),
            max_log_size: 1000,
        }
    }

    pub async fn add_breakpoint(&self, script_path: &Path, line_number: u32) -> Result<(), String> {
        let mut breakpoints = self.breakpoints.write().await;
        let script_breakpoints = breakpoints
            .entry(script_path.to_path_buf())
            .or_insert_with(Vec::new);

        if !script_breakpoints.contains(&line_number) {
            script_breakpoints.push(line_number);
            info!("🔴 添加斷點: {}:{}", script_path.display(), line_number);
            Ok(())
        } else {
            Err(format!(
                "斷點已存在: {}:{}",
                script_path.display(),
                line_number
            ))
        }
    }

    pub async fn remove_breakpoint(
        &self,
        script_path: &Path,
        line_number: u32,
    ) -> Result<(), String> {
        let mut breakpoints = self.breakpoints.write().await;
        if let Some(script_breakpoints) = breakpoints.get_mut(script_path) {
            if let Some(pos) = script_breakpoints.iter().position(|&l| l == line_number) {
                script_breakpoints.remove(pos);
                info!("🟢 移除斷點: {}:{}", script_path.display(), line_number);
                Ok(())
            } else {
                Err(format!(
                    "斷點未找到: {}:{}",
                    script_path.display(),
                    line_number
                ))
            }
        } else {
            Err(format!("腳本無斷點: {}", script_path.display()))
        }
    }

    pub async fn clear_breakpoints(&self, script_path: &Path) -> Result<(), String> {
        let mut breakpoints = self.breakpoints.write().await;
        if breakpoints.remove(script_path).is_some() {
            info!("🧹 清除所有斷點: {}", script_path.display());
            Ok(())
        } else {
            Err(format!("腳本無斷點: {}", script_path.display()))
        }
    }

    pub async fn get_breakpoints(&self, script_path: &Path) -> Vec<u32> {
        let breakpoints = self.breakpoints.read().await;
        breakpoints.get(script_path).cloned().unwrap_or_default()
    }

    pub async fn log_execution(&self, message: &str) {
        let mut log = self.execution_log.write().await;
        log.push(message.to_string());

        if log.len() > self.max_log_size {
            log.remove(0);
        }
    }

    pub async fn get_execution_log(&self, limit: usize) -> Vec<String> {
        let log = self.execution_log.read().await;
        let start = if log.len() > limit {
            log.len() - limit
        } else {
            0
        };
        log[start..].to_vec()
    }

    pub async fn clear_execution_log(&self) {
        let mut log = self.execution_log.write().await;
        log.clear();
        info!("📋 清除執行日誌");
    }

    pub async fn evaluate_expression(
        &self,
        expression: &str,
        scope: &mut Scope<'_>,
    ) -> Result<String, String> {
        match self.engine.execute_raw(expression, scope).await {
            Ok(_) => {
                let result = format!("表達式執行成功: {}", expression);
                self.log_execution(&result).await;
                Ok(result)
            }
            Err(e) => {
                let error = format!("表達式執行失敗: {} - {}", expression, e);
                self.log_execution(&error).await;
                Err(error)
            }
        }
    }

    pub async fn get_script_ast(&self, script_path: &Path) -> Result<String, String> {
        let scripts = self.engine.get_loaded_scripts().await;
        if scripts.contains(&script_path.to_path_buf()) {
            Ok(format!("AST 可用於: {}", script_path.display()))
        } else {
            Err(format!("腳本未加載: {}", script_path.display()))
        }
    }

    pub async fn get_variable_value(
        &self,
        variable_name: &str,
        scope: &Scope<'_>,
    ) -> Option<String> {
        scope
            .get_value::<rhai::Dynamic>(variable_name)
            .map(|value| format!("{:?}", value))
    }

    pub async fn step_execution(
        &self,
        script_path: &Path,
        current_line: u32,
    ) -> Result<u32, String> {
        let breakpoints = self.get_breakpoints(script_path).await;

        if breakpoints.contains(&current_line) {
            info!("⏸️ 在斷點暫停: {}:{}", script_path.display(), current_line);
            return Ok(current_line);
        }

        let next_line = current_line + 1;
        info!("➡️ 執行下一行: {}:{}", script_path.display(), next_line);
        Ok(next_line)
    }

    pub fn set_max_log_size(&mut self, size: usize) {
        self.max_log_size = size;
    }

    pub fn max_log_size(&self) -> usize {
        self.max_log_size
    }
}
