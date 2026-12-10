//! 追加式（Append-only）JSONL 審計日誌
//!
//! 提供營運審計與定向回檔所需的不可變事件流：
//! - 有界通道 + 專屬寫入執行緒，呼叫端僅做非阻塞派發，不阻塞 ECS／Tokio。
//! - 每筆記錄附帶 `prev_hash` / `entry_hash` 的雜湊鏈，可偵測竄改與斷鏈。
//!   此鏈為「竄改可偵測」而非密碼學等級簽章（雜湊採專案既有 MD5）。
//! - 依檔案大小自動輪替（`audit.<timestamp>.jsonl`），讀取時可還原完整順序。
//! - 帳號快照僅保留非機密欄位（不含密碼雜湊與會話金鑰），避免審計檔外洩憑證。
//!
//! # 寫入者約定
//!
//! 同一審計檔僅允許「單一寫入者」：伺服器程序或 `ops_admin` CLI 其一。
//! 若需離線執行回檔／快照，請先停止伺服器，避免兩個寫入者交錯造成雜湊鏈斷裂。
//! 若程序在寫入途中崩潰導致最後一行毀損，`AuditLog::open` 會 fail-closed；
//! 請先以 `audit-verify` 確認並人工截斷該行，再重新啟動寫入者。

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::persistence::account_manager::{
    AccountAccessLevel, AccountData, AccountStatus, CharacterData,
};
use crate::persistence::entity_repository::EntityData;

/// 雜湊鏈起始值
const GENESIS_HASH: &str = "00000000000000000000000000000000";

/// 預設審計佇列容量（有界）
pub const DEFAULT_AUDIT_QUEUE_CAPACITY: usize = 1024;

/// 預設單一審計檔大小上限（64 MiB，超過即輪替）
pub const DEFAULT_AUDIT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// 作用中的審計檔名
pub const ACTIVE_AUDIT_FILE: &str = "audit.jsonl";

/// 審計日誌錯誤
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// 檔案 I/O 失敗
    #[error("審計日誌 I/O 操作 '{operation}' 失敗: {source}")]
    Io {
        operation: String,
        #[source]
        source: io::Error,
    },

    /// JSON 序列化／反序列化失敗
    #[error("審計日誌序列化失敗: {0}")]
    Serialization(String),

    /// 有界佇列已滿（事件被丟棄）
    #[error("審計佇列已滿（容量 {capacity}），事件未寫入")]
    QueueFull { capacity: usize },

    /// 寫入執行緒已關閉
    #[error("審計日誌寫入執行緒已關閉")]
    Closed,

    /// 記錄格式毀損
    #[error("審計記錄第 {line} 行格式毀損: {reason}")]
    CorruptedEntry { line: usize, reason: String },

    /// 雜湊鏈驗證失敗
    #[error("審計雜湊鏈於 seq={seq} 驗證失敗: 預期 {expected}，實際 {actual}")]
    ChainMismatch {
        seq: u64,
        expected: String,
        actual: String,
    },

    /// 事件序號不連續
    #[error("審計事件序號不連續: 前一筆 seq={previous}，目前 seq={current}")]
    SequenceGap { previous: u64, current: u64 },
}

impl AuditError {
    fn io(operation: &str, source: io::Error) -> Self {
        Self::Io {
            operation: operation.to_string(),
            source,
        }
    }
}

/// 審計日誌結果類型
pub type AuditResult<T> = Result<T, AuditError>;

/// 可回檔的帳號非機密快照（刻意排除密碼雜湊、會話金鑰與到期時間）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountAuditSnapshot {
    pub username: String,
    pub email: String,
    pub created_at: u64,
    pub last_login: u64,
    pub status: AccountStatus,
    pub access_level: AccountAccessLevel,
    pub ip_addresses: Vec<String>,
    pub failed_attempts: u8,
    pub last_failed_attempt: u64,
    pub characters: Vec<CharacterAuditSnapshot>,
}

/// 可回檔的角色非機密快照
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterAuditSnapshot {
    pub name: String,
    pub entity_id: u64,
    pub created_at: u64,
    pub last_played: u64,
    pub total_play_time: u64,
    pub deleted: bool,
}

impl CharacterAuditSnapshot {
    fn from_character(character: &CharacterData) -> Self {
        Self {
            name: character.name.clone(),
            entity_id: character.entity_id,
            created_at: character.created_at,
            last_played: character.last_played,
            total_play_time: character.total_play_time,
            deleted: character.deleted,
        }
    }

    fn to_character(&self) -> CharacterData {
        CharacterData {
            name: self.name.clone(),
            entity_id: self.entity_id,
            created_at: self.created_at,
            last_played: self.last_played,
            total_play_time: self.total_play_time,
            deleted: self.deleted,
        }
    }
}

impl AccountAuditSnapshot {
    /// 由帳號資料建立去識別化快照
    pub fn from_account(account: &AccountData) -> Self {
        let mut characters: Vec<CharacterAuditSnapshot> = account
            .characters
            .iter()
            .map(CharacterAuditSnapshot::from_character)
            .collect();
        characters.sort_by(|a, b| a.name.cmp(&b.name));

        Self {
            username: account.username.clone(),
            email: account.email.clone(),
            created_at: account.created_at,
            last_login: account.last_login,
            status: account.status,
            access_level: account.access_level,
            ip_addresses: account.ip_addresses.clone(),
            failed_attempts: account.failed_attempts,
            last_failed_attempt: account.last_failed_attempt,
            characters,
        }
    }

    /// 將快照套用回帳號資料，僅覆寫非機密欄位並保留現行憑證與會話
    pub fn apply_to(&self, account: &mut AccountData) {
        account.username = self.username.clone();
        account.email = self.email.clone();
        account.created_at = self.created_at;
        account.last_login = self.last_login;
        account.status = self.status;
        account.access_level = self.access_level;
        account.ip_addresses = self.ip_addresses.clone();
        account.failed_attempts = self.failed_attempts;
        account.last_failed_attempt = self.last_failed_attempt;
        account.characters = self.characters.iter().map(|c| c.to_character()).collect();
    }

    /// 比較快照與現行帳號，回傳變更欄位名稱（供審計與 CLI 顯示）
    pub fn diff(&self, current: &AccountData) -> Vec<String> {
        let mut changes = Vec::new();
        if self.email != current.email {
            changes.push("email".to_string());
        }
        if self.status != current.status {
            changes.push("status".to_string());
        }
        if self.access_level != current.access_level {
            changes.push("access_level".to_string());
        }
        if self.ip_addresses != current.ip_addresses {
            changes.push("ip_addresses".to_string());
        }
        if self.failed_attempts != current.failed_attempts {
            changes.push("failed_attempts".to_string());
        }
        if self.last_failed_attempt != current.last_failed_attempt {
            changes.push("last_failed_attempt".to_string());
        }
        if self.last_login != current.last_login {
            changes.push("last_login".to_string());
        }
        if self.characters != sorted_character_snapshots(&current.characters) {
            changes.push("characters".to_string());
        }
        changes
    }
}

fn sorted_character_snapshots(characters: &[CharacterData]) -> Vec<CharacterAuditSnapshot> {
    let mut snapshots: Vec<CharacterAuditSnapshot> = characters
        .iter()
        .map(CharacterAuditSnapshot::from_character)
        .collect();
    snapshots.sort_by(|a, b| a.name.cmp(&b.name));
    snapshots
}

/// 審計事件種類（JSON 以 `type` 標籤區分）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuditAction {
    ServerStarted {
        version: String,
    },
    ServerStopped {
        reason: String,
    },
    BackupCreated {
        backup_id: String,
        path: String,
        size_bytes: u64,
        checksum_md5: String,
    },
    BackupRestored {
        backup_id: String,
        backup_path: String,
        target_path: String,
        safety_backup: Option<String>,
    },
    BackupPruned {
        backup_id: String,
        path: String,
    },
    AccountStateSnapshot {
        account: String,
        snapshot: AccountAuditSnapshot,
    },
    AccountStateRolledBack {
        account: String,
        snapshot: AccountAuditSnapshot,
        as_of_ms: u64,
        source_seq: u64,
    },
    EntityStateSnapshot {
        entity_id: u64,
        data: EntityData,
    },
    EntityStateRolledBack {
        entity_id: u64,
        data: EntityData,
        as_of_ms: u64,
        source_seq: u64,
    },
    TradeSettled {
        from_account: String,
        to_account: String,
        amount: u64,
        item_serials: Vec<u32>,
    },
    ItemGranted {
        account: String,
        item_serial: u32,
        amount: u32,
        source: String,
    },
    ItemConsumed {
        account: String,
        item_serial: u32,
        amount: u32,
        reason: String,
    },
    MonsterDrop {
        account: Option<String>,
        item_serial: u32,
        amount: u32,
        monster_serial: u32,
    },
    AdminAction {
        account: String,
        command: String,
    },
}

impl AuditAction {
    /// 事件涉及的帳號清單（交易事件包含雙方）
    pub fn accounts(&self) -> Vec<&str> {
        match self {
            AuditAction::ServerStarted { .. }
            | AuditAction::ServerStopped { .. }
            | AuditAction::BackupCreated { .. }
            | AuditAction::BackupRestored { .. }
            | AuditAction::BackupPruned { .. }
            | AuditAction::EntityStateSnapshot { .. }
            | AuditAction::EntityStateRolledBack { .. } => Vec::new(),
            AuditAction::AccountStateSnapshot { account, .. }
            | AuditAction::AccountStateRolledBack { account, .. }
            | AuditAction::ItemGranted { account, .. }
            | AuditAction::ItemConsumed { account, .. }
            | AuditAction::AdminAction { account, .. } => vec![account.as_str()],
            AuditAction::TradeSettled {
                from_account,
                to_account,
                ..
            } => vec![from_account.as_str(), to_account.as_str()],
            AuditAction::MonsterDrop { account, .. } => account.as_deref().into_iter().collect(),
        }
    }

    /// 事件涉及的實體 ID（若適用）
    pub fn entity_id(&self) -> Option<u64> {
        match self {
            AuditAction::EntityStateSnapshot { entity_id, .. }
            | AuditAction::EntityStateRolledBack { entity_id, .. } => Some(*entity_id),
            _ => None,
        }
    }

    /// 事件種類名稱（供 CLI 顯示與過濾）
    pub fn kind(&self) -> &'static str {
        match self {
            AuditAction::ServerStarted { .. } => "server_started",
            AuditAction::ServerStopped { .. } => "server_stopped",
            AuditAction::BackupCreated { .. } => "backup_created",
            AuditAction::BackupRestored { .. } => "backup_restored",
            AuditAction::BackupPruned { .. } => "backup_pruned",
            AuditAction::AccountStateSnapshot { .. } => "account_state_snapshot",
            AuditAction::AccountStateRolledBack { .. } => "account_state_rolled_back",
            AuditAction::EntityStateSnapshot { .. } => "entity_state_snapshot",
            AuditAction::EntityStateRolledBack { .. } => "entity_state_rolled_back",
            AuditAction::TradeSettled { .. } => "trade_settled",
            AuditAction::ItemGranted { .. } => "item_granted",
            AuditAction::ItemConsumed { .. } => "item_consumed",
            AuditAction::MonsterDrop { .. } => "monster_drop",
            AuditAction::AdminAction { .. } => "admin_action",
        }
    }
}

/// 待寫入的審計事件（序號、時間與雜湊由寫入執行緒補齊）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub actor: String,
    pub account: Option<String>,
    pub entity_id: Option<u64>,
    pub action: AuditAction,
}

impl AuditEvent {
    /// 由操作者與動作建立事件
    pub fn new(actor: impl Into<String>, action: AuditAction) -> Self {
        let account = match action.accounts().as_slice() {
            [only] => Some((*only).to_string()),
            _ => None,
        };
        let entity_id = action.entity_id();
        Self {
            actor: actor.into(),
            account,
            entity_id,
            action,
        }
    }
}

/// 已落盤的審計記錄（含雜湊鏈欄位）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub actor: String,
    pub account: Option<String>,
    pub entity_id: Option<u64>,
    pub action: AuditAction,
    pub prev_hash: String,
    pub entry_hash: String,
}

impl AuditRecord {
    /// 重新計算並比對本筆記錄的雜湊
    pub fn has_valid_hash(&self) -> bool {
        compute_entry_hash(
            &self.prev_hash,
            self.seq,
            self.timestamp_ms,
            &self.actor,
            self.account.as_deref(),
            self.entity_id,
            &self.action,
        ) == self.entry_hash
    }
}

/// 雜湊鏈驗證摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainVerification {
    pub record_count: usize,
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
}

/// 審計日誌設定
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLogConfig {
    /// 作用中審計檔路徑（輪替檔會放在同一目錄）
    pub path: PathBuf,
    /// 有界佇列容量
    pub queue_capacity: usize,
    /// 單檔大小上限（0 表示不輪替）
    pub max_file_bytes: u64,
}

impl AuditLogConfig {
    /// 以指定檔案路徑建立預設設定
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            queue_capacity: DEFAULT_AUDIT_QUEUE_CAPACITY,
            max_file_bytes: DEFAULT_AUDIT_MAX_FILE_BYTES,
        }
    }

    /// 覆寫有界佇列容量
    pub fn with_queue_capacity(mut self, capacity: usize) -> Self {
        self.queue_capacity = capacity.max(1);
        self
    }

    /// 覆寫單檔大小上限
    pub fn with_max_file_bytes(mut self, max_file_bytes: u64) -> Self {
        self.max_file_bytes = max_file_bytes;
        self
    }
}

enum AuditCommand {
    Append(Box<AuditEvent>),
    Flush(mpsc::Sender<AuditResult<()>>),
    Shutdown(mpsc::Sender<AuditResult<()>>),
}

struct AuditLogInner {
    path: PathBuf,
    queue_capacity: usize,
    tx: Mutex<Option<SyncSender<AuditCommand>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
}

impl Drop for AuditLogInner {
    fn drop(&mut self) {
        let sender = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = sender {
            let _ = tx.send(AuditCommand::Shutdown(mpsc::channel().0));
            drop(tx);
        }

        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take()
            && thread::current().id() != handle.thread().id()
        {
            let _ = handle.join();
        }
    }
}

/// 審計日誌可共享控制柄
#[derive(Clone)]
pub struct AuditLog {
    inner: Arc<AuditLogInner>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog")
            .field("path", &self.inner.path)
            .field("queue_capacity", &self.inner.queue_capacity)
            .field("dropped", &self.inner.dropped.load(Ordering::Relaxed))
            .finish()
    }
}

impl AuditLog {
    /// 開啟（或接續）審計日誌並啟動專屬寫入執行緒
    pub fn open(config: AuditLogConfig) -> AuditResult<Self> {
        let path = config.path;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| AuditError::io("建立審計日誌目錄", e))?;
        }

        let (seq, last_hash) = read_tail_state(&path)?;

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| AuditError::io("開啟審計日誌", e))?;
        let current_bytes = file
            .metadata()
            .map_err(|e| AuditError::io("讀取審計日誌大小", e))?
            .len();

        let state = AuditWriterState {
            file: BufWriter::new(file),
            current_path: path.clone(),
            current_bytes,
            seq,
            last_hash,
            max_file_bytes: config.max_file_bytes,
            fatal: None,
        };

        let capacity = config.queue_capacity.max(1);
        let (tx, rx) = mpsc::sync_channel::<AuditCommand>(capacity);
        let worker = thread::Builder::new()
            .name("ardor-audit-writer".to_string())
            .spawn(move || writer_loop(rx, state))
            .map_err(|e| AuditError::io("啟動審計寫入執行緒", e))?;

        Ok(Self {
            inner: Arc::new(AuditLogInner {
                path,
                queue_capacity: capacity,
                tx: Mutex::new(Some(tx)),
                worker: Mutex::new(Some(worker)),
                dropped: AtomicU64::new(0),
            }),
        })
    }

    /// 作用中審計檔路徑
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// 因佇列滿而丟棄的事件數
    pub fn dropped_events(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// 以非阻塞方式派發審計事件
    pub fn emit(&self, actor: &str, action: AuditAction) -> AuditResult<()> {
        let event = AuditEvent::new(actor, action);
        self.emit_event(event)
    }

    /// 以非阻塞方式派發已建構的審計事件
    pub fn emit_event(&self, event: AuditEvent) -> AuditResult<()> {
        let sender = {
            let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };

        let Some(sender) = sender else {
            return Err(AuditError::Closed);
        };

        match sender.try_send(AuditCommand::Append(Box::new(event))) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.inner.dropped.fetch_add(1, Ordering::Relaxed);
                Err(AuditError::QueueFull {
                    capacity: self.inner.queue_capacity,
                })
            }
            Err(TrySendError::Disconnected(_)) => Err(AuditError::Closed),
        }
    }

    /// 同步等待先前事件落盤並刷盤
    pub fn flush_blocking(&self) -> AuditResult<()> {
        let sender = {
            let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone().ok_or(AuditError::Closed)?
        };

        let (ack_tx, ack_rx) = mpsc::channel();
        sender
            .send(AuditCommand::Flush(ack_tx))
            .map_err(|_| AuditError::Closed)?;

        ack_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|e| AuditError::io("等待審計日誌刷盤", io::Error::other(e.to_string())))?
    }

    /// 非同步等待先前事件落盤（透過 `spawn_blocking`）
    pub async fn flush(&self) -> AuditResult<()> {
        let log = self.clone();
        tokio::task::spawn_blocking(move || log.flush_blocking())
            .await
            .map_err(|e| {
                AuditError::io("非同步審計刷盤任務失敗", io::Error::other(e.to_string()))
            })?
    }

    /// 停止寫入執行緒並完成最終刷盤
    pub fn shutdown(&self) -> AuditResult<()> {
        let sender = {
            let mut guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };

        let mut outcome = Ok(());
        if let Some(sender) = sender {
            let (ack_tx, ack_rx) = mpsc::channel();
            if sender.send(AuditCommand::Shutdown(ack_tx)).is_ok() {
                match ack_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(result) => outcome = result,
                    Err(e) => {
                        outcome = Err(AuditError::io(
                            "等待審計關閉",
                            io::Error::other(e.to_string()),
                        ))
                    }
                }
            }
        }

        let worker = {
            let mut guard = self.inner.worker.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(handle) = worker
            && thread::current().id() != handle.thread().id()
            && handle.join().is_err()
        {
            return Err(AuditError::io(
                "等待審計寫入執行緒結束",
                io::Error::other("寫入執行緒 panic"),
            ));
        }

        outcome
    }
}

struct AuditWriterState {
    file: BufWriter<File>,
    current_path: PathBuf,
    current_bytes: u64,
    seq: u64,
    last_hash: String,
    max_file_bytes: u64,
    fatal: Option<String>,
}

impl AuditWriterState {
    fn append(&mut self, event: AuditEvent) -> AuditResult<()> {
        if let Some(reason) = &self.fatal {
            return Err(AuditError::Serialization(format!(
                "審計寫入執行緒已失效: {}",
                reason
            )));
        }

        let seq = self.seq.saturating_add(1);
        let timestamp_ms = now_millis();
        let entry_hash = compute_entry_hash(
            &self.last_hash,
            seq,
            timestamp_ms,
            &event.actor,
            event.account.as_deref(),
            event.entity_id,
            &event.action,
        );
        let record = AuditRecord {
            seq,
            timestamp_ms,
            actor: event.actor,
            account: event.account,
            entity_id: event.entity_id,
            action: event.action,
            prev_hash: self.last_hash.clone(),
            entry_hash,
        };

        let mut line =
            serde_json::to_string(&record).map_err(|e| AuditError::Serialization(e.to_string()))?;
        line.push('\n');

        if self.max_file_bytes > 0
            && self.current_bytes > 0
            && self.current_bytes.saturating_add(line.len() as u64) > self.max_file_bytes
        {
            self.rotate()?;
        }

        if let Err(e) = self.file.write_all(line.as_bytes()) {
            let reason = format!("{}", e);
            self.fatal = Some(reason.clone());
            return Err(AuditError::io("寫入審計記錄", e));
        }

        self.current_bytes = self.current_bytes.saturating_add(line.len() as u64);
        self.seq = seq;
        self.last_hash = record.entry_hash;
        Ok(())
    }

    fn rotate(&mut self) -> AuditResult<()> {
        self.file
            .flush()
            .map_err(|e| AuditError::io("輪替前刷新審計日誌", e))?;

        let dir = self
            .current_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let rotated = next_rotated_path(&dir);

        fs::rename(&self.current_path, &rotated).map_err(|e| AuditError::io("輪替審計日誌", e))?;

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.current_path)
            .map_err(|e| AuditError::io("建立新審計日誌", e))?;

        self.file = BufWriter::new(file);
        self.current_bytes = 0;
        Ok(())
    }

    fn flush_and_sync(&mut self) -> AuditResult<()> {
        self.file
            .flush()
            .map_err(|e| AuditError::io("刷新審計日誌", e))?;
        self.file
            .get_ref()
            .sync_all()
            .map_err(|e| AuditError::io("同步審計日誌至磁碟", e))?;

        if let Some(reason) = &self.fatal {
            return Err(AuditError::Serialization(format!(
                "審計寫入執行緒已失效: {}",
                reason
            )));
        }
        Ok(())
    }
}

fn writer_loop(rx: mpsc::Receiver<AuditCommand>, mut state: AuditWriterState) {
    while let Ok(command) = rx.recv() {
        match command {
            AuditCommand::Append(event) => {
                if let Err(err) = state.append(*event) {
                    error!("審計事件寫入失敗: {}", err);
                }
            }
            AuditCommand::Flush(ack) => {
                let result = state.flush_and_sync();
                if let Err(err) = &result {
                    warn!("審計日誌刷盤失敗: {}", err);
                }
                let _ = ack.send(result);
            }
            AuditCommand::Shutdown(ack) => {
                let result = state.flush_and_sync();
                let _ = ack.send(result);
                break;
            }
        }
    }
}

fn next_rotated_path(dir: &Path) -> PathBuf {
    let base = now_millis();
    for offset in 0..1000u64 {
        let candidate = dir.join(format!("audit.{:020}.jsonl", base.saturating_add(offset)));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("audit.{}.jsonl", base))
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn compute_entry_hash(
    prev_hash: &str,
    seq: u64,
    timestamp_ms: u64,
    actor: &str,
    account: Option<&str>,
    entity_id: Option<u64>,
    action: &AuditAction,
) -> String {
    let value = serde_json::json!([
        prev_hash,
        seq,
        timestamp_ms,
        actor,
        account,
        entity_id,
        action
    ]);
    let canonical = serde_json::to_string(&canonicalize_json(value)).unwrap_or_default();
    format!("{:x}", md5::compute(canonical.as_bytes()))
}

/// 遞迴排序 JSON 物件鍵值，消除 `HashMap` 迭代順序造成的雜湊不穩定
fn canonicalize_json(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;

    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map
                .into_iter()
                .map(|(key, value)| (key, canonicalize_json(value)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize_json).collect()),
        other => other,
    }
}

fn read_tail_state(path: &Path) -> AuditResult<(u64, String)> {
    if !path.exists() {
        return Ok((0, GENESIS_HASH.to_string()));
    }

    let file = File::open(path).map_err(|e| AuditError::io("開啟既有審計日誌", e))?;
    let mut last: Option<AuditRecord> = None;
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|e| AuditError::io("讀取既有審計日誌", e))?;
        if line.trim().is_empty() {
            continue;
        }
        let record: AuditRecord =
            serde_json::from_str(&line).map_err(|e| AuditError::CorruptedEntry {
                line: index + 1,
                reason: e.to_string(),
            })?;
        if !record.has_valid_hash() {
            return Err(AuditError::ChainMismatch {
                seq: record.seq,
                expected: compute_entry_hash(
                    &record.prev_hash,
                    record.seq,
                    record.timestamp_ms,
                    &record.actor,
                    record.account.as_deref(),
                    record.entity_id,
                    &record.action,
                ),
                actual: record.entry_hash,
            });
        }
        if let Some(previous) = &last {
            if record.prev_hash != previous.entry_hash {
                return Err(AuditError::ChainMismatch {
                    seq: record.seq,
                    expected: previous.entry_hash.clone(),
                    actual: record.prev_hash,
                });
            }
            if record.seq != previous.seq.saturating_add(1) {
                return Err(AuditError::SequenceGap {
                    previous: previous.seq,
                    current: record.seq,
                });
            }
        }
        last = Some(record);
    }

    Ok(match last {
        Some(record) => (record.seq, record.entry_hash),
        None => (0, GENESIS_HASH.to_string()),
    })
}

/// 讀取單一審計檔的全部記錄
pub fn read_records(path: &Path) -> AuditResult<Vec<AuditRecord>> {
    let mut records = Vec::new();
    read_records_into(path, &mut records)?;
    Ok(records)
}

fn read_records_into(path: &Path, out: &mut Vec<AuditRecord>) -> AuditResult<()> {
    let file = File::open(path).map_err(|e| AuditError::io("開啟審計日誌", e))?;
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|e| AuditError::io("讀取審計日誌", e))?;
        if line.trim().is_empty() {
            continue;
        }
        let record: AuditRecord =
            serde_json::from_str(&line).map_err(|e| AuditError::CorruptedEntry {
                line: index + 1,
                reason: e.to_string(),
            })?;
        out.push(record);
    }
    Ok(())
}

/// 讀取目錄內所有審計檔（輪替檔依時間排序，作用中檔最後）
pub fn read_records_in_dir(dir: &Path) -> AuditResult<Vec<AuditRecord>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| AuditError::io("列舉審計目錄", e))? {
        let entry = entry.map_err(|e| AuditError::io("讀取審計目錄項目", e))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            files.push(path);
        }
    }

    files.sort_by(|a, b| {
        let a_active = a.file_name().is_some_and(|n| n == ACTIVE_AUDIT_FILE);
        let b_active = b.file_name().is_some_and(|n| n == ACTIVE_AUDIT_FILE);
        a_active.cmp(&b_active).then_with(|| a.cmp(b))
    });

    let mut records = Vec::new();
    for file in files {
        read_records_into(&file, &mut records)?;
    }
    Ok(records)
}

/// 驗證記錄的雜湊鏈與序號連續性
///
/// 只驗證傳入區段內部的一致性；若刻意刪除最舊的輪替檔，剩餘區段仍會通過
/// （無法偵測頭部截斷），因此請搭配 `prune` 以外的備份／保存策略使用。
pub fn verify_chain(records: &[AuditRecord]) -> AuditResult<ChainVerification> {
    let mut previous: Option<&AuditRecord> = None;

    for record in records {
        let expected = compute_entry_hash(
            &record.prev_hash,
            record.seq,
            record.timestamp_ms,
            &record.actor,
            record.account.as_deref(),
            record.entity_id,
            &record.action,
        );
        if expected != record.entry_hash {
            return Err(AuditError::ChainMismatch {
                seq: record.seq,
                expected,
                actual: record.entry_hash.clone(),
            });
        }

        if let Some(prev) = previous {
            if record.prev_hash != prev.entry_hash {
                return Err(AuditError::ChainMismatch {
                    seq: record.seq,
                    expected: prev.entry_hash.clone(),
                    actual: record.prev_hash.clone(),
                });
            }
            if record.seq != prev.seq.saturating_add(1) {
                return Err(AuditError::SequenceGap {
                    previous: prev.seq,
                    current: record.seq,
                });
            }
        }

        previous = Some(record);
    }

    Ok(ChainVerification {
        record_count: records.len(),
        first_seq: records.first().map(|r| r.seq),
        last_seq: records.last().map(|r| r.seq),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::account_manager::AccountStatus;
    use tempfile::tempdir;

    fn sample_account(username: &str, email: &str) -> AccountData {
        AccountData {
            username: username.to_string(),
            password_hash: "deadbeef".to_string(),
            email: email.to_string(),
            created_at: 100,
            last_login: 200,
            status: AccountStatus::Active,
            access_level: AccountAccessLevel::Player,
            characters: vec![CharacterData {
                name: "Avatar".to_string(),
                entity_id: 42,
                created_at: 110,
                last_played: 250,
                total_play_time: 3600,
                deleted: false,
            }],
            ip_addresses: vec!["127.0.0.1".to_string()],
            failed_attempts: 0,
            last_failed_attempt: 0,
            session_key: Some("session-secret".to_string()),
            session_expiry: Some(999),
        }
    }

    #[test]
    fn test_emit_flush_and_verify_chain() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("audit/audit.jsonl");
        let log = AuditLog::open(AuditLogConfig::new(&path).with_queue_capacity(16))
            .expect("開啟審計日誌失敗");

        log.emit(
            "tester",
            AuditAction::AdminAction {
                account: "alice".to_string(),
                command: "noop".to_string(),
            },
        )
        .expect("寫入審計事件失敗");
        log.emit(
            "tester",
            AuditAction::BackupCreated {
                backup_id: "backup-1".to_string(),
                path: "backups/backup-1.sqlite".to_string(),
                size_bytes: 4096,
                checksum_md5: "abc".to_string(),
            },
        )
        .expect("寫入審計事件失敗");
        log.flush_blocking().expect("刷盤失敗");

        let records = read_records(&path).expect("讀取審計記錄失敗");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].seq, 1);
        assert_eq!(records[0].prev_hash, GENESIS_HASH);
        assert_eq!(records[1].account.as_deref(), None);
        assert_eq!(records[0].account.as_deref(), Some("alice"));

        let verification = verify_chain(&records).expect("驗證雜湊鏈失敗");
        assert_eq!(verification.record_count, 2);
        assert_eq!(verification.first_seq, Some(1));
        assert_eq!(verification.last_seq, Some(2));
    }

    #[test]
    fn test_shutdown_then_emit_returns_closed() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("audit.jsonl");
        let log = AuditLog::open(AuditLogConfig::new(&path)).expect("開啟審計日誌失敗");

        log.shutdown().expect("關閉審計日誌失敗");
        let err = log
            .emit(
                "tester",
                AuditAction::ServerStarted {
                    version: "test".to_string(),
                },
            )
            .expect_err("關閉後寫入應失敗");
        assert!(matches!(err, AuditError::Closed));
    }

    #[test]
    fn test_rotation_preserves_order_and_chain() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("audit/audit.jsonl");
        let log = AuditLog::open(
            AuditLogConfig::new(&path)
                .with_queue_capacity(64)
                .with_max_file_bytes(300),
        )
        .expect("開啟審計日誌失敗");

        for index in 0..12 {
            log.emit(
                "tester",
                AuditAction::AdminAction {
                    account: format!("user-{}", index),
                    command: "rotate".to_string(),
                },
            )
            .expect("寫入審計事件失敗");
        }
        log.flush_blocking().expect("刷盤失敗");

        let audit_dir = path.parent().expect("審計目錄不存在");
        let rotated = fs::read_dir(audit_dir)
            .expect("列舉審計目錄失敗")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .count();
        assert!(rotated > 1, "應產生輪替檔，實際檔案數={}", rotated);

        let records = read_records_in_dir(audit_dir).expect("讀取審計目錄失敗");
        assert_eq!(records.len(), 12);
        let verification = verify_chain(&records).expect("驗證輪替後雜湊鏈失敗");
        assert_eq!(verification.last_seq, Some(12));
    }

    #[test]
    fn test_tampered_record_breaks_chain() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("audit.jsonl");
        let log = AuditLog::open(AuditLogConfig::new(&path)).expect("開啟審計日誌失敗");
        for index in 0..3 {
            log.emit(
                "tester",
                AuditAction::AdminAction {
                    account: format!("user-{}", index),
                    command: "record".to_string(),
                },
            )
            .expect("寫入審計事件失敗");
        }
        log.flush_blocking().expect("刷盤失敗");

        let mut records = read_records(&path).expect("讀取審計記錄失敗");
        records[1].timestamp_ms = records[1].timestamp_ms.saturating_add(1);
        let err = verify_chain(&records).expect_err("竄改後應驗證失敗");
        assert!(matches!(err, AuditError::ChainMismatch { .. }));
    }

    #[test]
    fn test_reopen_continues_chain_with_entity_snapshots() {
        use std::collections::HashMap;

        let dir = tempdir().expect("建立臨時目錄失敗");
        let path = dir.path().join("audit.jsonl");
        let data = EntityData {
            entity_id: 9,
            components: HashMap::from([
                ("Transform".to_string(), vec![1, 2, 3]),
                ("Inventory".to_string(), vec![4, 5, 6]),
                ("Tag".to_string(), vec![7, 8, 9]),
            ]),
            last_modified: 42,
            version: 1,
        };

        {
            let log = AuditLog::open(AuditLogConfig::new(&path)).expect("開啟審計日誌失敗");
            log.emit(
                "tester",
                AuditAction::EntityStateSnapshot {
                    entity_id: 9,
                    data: data.clone(),
                },
            )
            .expect("寫入審計事件失敗");
            log.flush_blocking().expect("刷盤失敗");
            log.shutdown().expect("關閉審計日誌失敗");
        }

        {
            let log = AuditLog::open(AuditLogConfig::new(&path)).expect("重開審計日誌失敗");
            log.emit(
                "tester",
                AuditAction::EntityStateSnapshot { entity_id: 9, data },
            )
            .expect("續寫審計事件失敗");
            log.flush_blocking().expect("刷盤失敗");
        }

        let records = read_records(&path).expect("讀取審計記錄失敗");
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].seq, 2);
        verify_chain(&records).expect("重開後雜湊鏈應保持有效");
    }

    #[test]
    fn test_account_snapshot_redacts_credentials_and_restores_profile() {
        let original = sample_account("alice", "old@example.com");
        let snapshot = AccountAuditSnapshot::from_account(&original);
        let serialized = serde_json::to_string(&snapshot).expect("序列化快照失敗");
        assert!(!serialized.contains("deadbeef"), "不得寫入密碼雜湊");
        assert!(!serialized.contains("session-secret"), "不得寫入會話金鑰");

        let mut current = sample_account("alice", "new@example.com");
        current.password_hash = "current-hash".to_string();
        current.session_key = Some("current-session".to_string());
        current.status = AccountStatus::Banned;

        let changes = snapshot.diff(&current);
        assert!(changes.contains(&"email".to_string()));
        assert!(changes.contains(&"status".to_string()));

        snapshot.apply_to(&mut current);
        assert_eq!(current.email, "old@example.com");
        assert_eq!(current.status, AccountStatus::Active);
        assert_eq!(current.password_hash, "current-hash");
        assert_eq!(current.session_key.as_deref(), Some("current-session"));
        assert!(snapshot.diff(&current).is_empty());
    }
}
