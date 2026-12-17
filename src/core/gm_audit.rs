//! 高權限 GM 指令操作稽核日誌（`GM-11`）。
//!
//! ECS Tick 內僅負責組裝 [`GmAuditRecord`] 並投遞，實際磁碟附加寫入一律交給
//! `tokio::runtime::Handle::spawn_blocking`，因此絕不在 Bevy 系統或 Tokio 工作執行緒中
//! 執行阻塞式 I/O。寫入格式為 JSONL（每行一筆 JSON），檔案路徑預設
//! [`GM_AUDIT_LOG_PATH`]，可由 [`GmAuditLog::new`] 覆寫。
//!
//! 為預留與 Web 管理後台共用，[`GmAuditRecord`] 與 [`append_record_blocking`] 皆為公開 API，
//! 後台稽核任務可直接呼叫同一寫入函式輸出相同欄位結構。
//!
//! 任何失敗（無 Tokio 執行環境、inflight 佇列已滿、開檔或寫入錯誤）僅以 `tracing::warn!`
//! 記錄並丟棄該筆資料，不引發 Panic。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bevy_ecs::prelude::Resource;
use chrono::{FixedOffset, Utc};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tracing::warn;

static AUDIT_FALLBACK_RUNTIME: Lazy<tokio::runtime::Runtime> =
    Lazy::new(|| tokio::runtime::Runtime::new().expect("GM 稽核 fallback runtime"));

/// 預設稽核日誌檔案路徑（與 GM 指令稽核共用，Web 後台可讀取同一份紀錄）
pub const GM_AUDIT_LOG_PATH: &str = "database/audit/admin_audit.log";

/// 同時排隊等待落盤的稽核筆數上限；超出時丟棄並記錄警告，避免阻塞任務無限膨脹。
pub const GM_AUDIT_MAX_INFLIGHT: usize = 256;

/// 單筆 GM 指令稽核紀錄。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmAuditRecord {
    /// 發生時間（UTC+8，RFC 3339 風格字串）
    pub timestamp_utc8: String,
    /// 執行者角色名稱（無法解析時為 `unknown`）
    pub operator: String,
    /// 執行者 GM 權限等級原始數值
    pub access_level: u8,
    /// 會話識別碼
    pub session_id: u64,
    /// 執行者網路序列號
    pub player_serial: u32,
    /// 指令名稱（不含 `[`／`.` 前綴）
    pub command: String,
    /// 原始參數字串
    pub args: String,
    /// 目標 Serial（地面座標或無特定目標時為 `None`）
    pub target_serial: Option<u32>,
    /// 目標補充描述（例如 `map=1 x=100 y=200 z=0` 或角色名稱）
    pub target_detail: Option<String>,
    /// 處理結果（`ok`／`denied`／`pending`／`cancelled`／`failed` 等）
    pub outcome: String,
}

impl GmAuditRecord {
    /// 建立一筆稽核紀錄；時間自動填入當前 UTC+8。
    pub fn new(
        operator: impl Into<String>,
        access_level: u8,
        session_id: u64,
        player_serial: u32,
        command: impl Into<String>,
        args: impl Into<String>,
    ) -> Self {
        Self {
            timestamp_utc8: now_utc8(),
            operator: operator.into(),
            access_level,
            session_id,
            player_serial,
            command: command.into(),
            args: args.into(),
            target_serial: None,
            target_detail: None,
            outcome: "ok".to_string(),
        }
    }

    /// 設定目標 Serial。
    pub fn with_target_serial(mut self, serial: Option<u32>) -> Self {
        self.target_serial = serial;
        self
    }

    /// 設定目標補充描述。
    pub fn with_target_detail(mut self, detail: impl Into<Option<String>>) -> Self {
        self.target_detail = detail.into();
        self
    }

    /// 設定處理結果。
    pub fn with_outcome(mut self, outcome: impl Into<String>) -> Self {
        self.outcome = outcome.into();
        self
    }
}

/// 當前 UTC+8 時間字串（秒級精度，避免毫秒時區歧義）。
fn now_utc8() -> String {
    const UTC8_OFFSET_SECS: i32 = 8 * 3600;
    match FixedOffset::east_opt(UTC8_OFFSET_SECS) {
        Some(offset) => Utc::now()
            .with_timezone(&offset)
            .format("%Y-%m-%dT%H:%M:%S%:z")
            .to_string(),
        None => Utc::now().to_rfc3339(),
    }
}

/// 以阻塞方式將單筆稽核紀錄附加寫入指定檔案（JSONL）。
///
/// 僅可由 `spawn_blocking`／獨立寫入執行緒呼叫；Web 後台稽核任務可直接重用。
pub fn append_record_blocking(path: &Path, record: &GmAuditRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&payload)?;
    file.write_all(b"\n")?;
    file.flush()
}

/// GM 稽核日誌 ECS 資源（持有寫入路徑與 inflight 計數）。
#[derive(Resource, Debug, Clone)]
pub struct GmAuditLog {
    path: Arc<PathBuf>,
    in_flight: Arc<AtomicUsize>,
}

impl Default for GmAuditLog {
    fn default() -> Self {
        Self::new(GM_AUDIT_LOG_PATH)
    }
}

impl GmAuditLog {
    /// 以指定路徑建立稽核日誌資源。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Arc::new(path.into()),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// 取得目前寫入路徑（供 Web 後台共用讀取）。
    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    /// 目前排隊等待落盤的筆數（供監控與測試使用）。
    #[allow(dead_code)]
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// 非阻塞投遞一筆稽核紀錄；成功排入背景 `spawn_blocking` 時回傳 `true`。
    pub fn record(&self, record: GmAuditRecord) -> bool {
        let reserved = self
            .in_flight
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < GM_AUDIT_MAX_INFLIGHT).then_some(count + 1)
            });
        if reserved.is_err() {
            warn!(
                path = %self.path.display(),
                command = %record.command,
                "GM 稽核佇列已滿，丟棄本筆紀錄"
            );
            return false;
        }

        let handle = match tokio::runtime::Handle::try_current() {
            Ok(h) => h,
            Err(_) => AUDIT_FALLBACK_RUNTIME.handle().clone(),
        };

        let path = Arc::clone(&self.path);
        let in_flight = Arc::clone(&self.in_flight);
        handle.spawn_blocking(move || {
            if let Err(error) = append_record_blocking(path.as_path(), &record) {
                warn!(
                    path = %path.display(),
                    command = %record.command,
                    %error,
                    "GM 稽核紀錄寫入失敗"
                );
            }
            in_flight.fetch_sub(1, Ordering::Relaxed);
        });
        true
    }
}

/// 若世界已插入 [`GmAuditLog`] 資源則投遞紀錄（缺資源時僅記錄警告，不影響指令執行）。
pub fn record_in_world(world: &bevy_ecs::prelude::World, record: GmAuditRecord) {
    match world.get_resource::<GmAuditLog>() {
        Some(log) => {
            log.record(record);
        }
        None => warn!(
            command = %record.command,
            "GmAuditLog 資源尚未初始化，GM 操作未落盤"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("ardor_gm_audit_{tag}_{unique}.log"))
    }

    #[test]
    fn append_record_blocking_writes_jsonl_line() {
        let path = temp_path("append");
        let record = GmAuditRecord::new("Tester", 2, 7, 0x40, "telegm", "1 100 200")
            .with_target_serial(Some(0x0000_0100))
            .with_target_detail(Some("map=1 x=100 y=200 z=0".to_string()))
            .with_outcome("ok");

        assert!(append_record_blocking(&path, &record).is_ok());
        assert!(append_record_blocking(&path, &record).is_ok());

        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "每次寫入應追加一行 JSONL");
        let parsed: GmAuditRecord = serde_json::from_str(lines[0]).expect("稽核紀錄應為合法 JSON");
        assert_eq!(parsed.command, "telegm");
        assert_eq!(parsed.outcome, "ok");
        assert!(parsed.timestamp_utc8.contains('T'));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn record_without_runtime_is_dropped_safely() {
        let path = temp_path("noruntime");
        let log = GmAuditLog::new(&path);
        let handled = log.record(GmAuditRecord::new("Tester", 2, 7, 0x40, "go", "1 10 20"));
        assert!(handled, "無當前 Tokio runtime 時應由 fallback runtime 接手寫入");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while log.in_flight() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(log.in_flight(), 0);
        let _ = std::fs::remove_file(&path);
    }
}
