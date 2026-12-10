//! SQLite 一致性備份、驗證、還原與保留策略
//!
//! 以 `VACUUM INTO` 產生單檔一致快照（可於伺服器運行中執行，不阻塞寫入者），
//! 並以 manifest 記錄大小、MD5 校驗與 `PRAGMA integrity_check` 結果。
//! 還原流程預設先建立 `pre-restore` 安全備份，且偵測到 `-wal` / `-shm` /
//! `-journal` 時拒絕還原，避免覆寫執行中或未乾淨關閉的資料庫。

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::persistence::ops::error::{OpsError, OpsResult};

/// 預設保留備份份數
pub const DEFAULT_BACKUP_RETENTION: usize = 14;

/// Web 管理後台手動熱備份標籤（作為備份 `backup_id` 前綴）
pub const MANUAL_WEB_BACKUP_LABEL: &str = "manual-web";

/// 備份管理設定
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupConfig {
    /// 來源 SQLite 資料庫檔案
    pub source_db: PathBuf,
    /// 備份輸出目錄
    pub backup_dir: PathBuf,
    /// 保留份數（prune 預設值）
    pub max_backups: usize,
}

impl BackupConfig {
    /// 以來源資料庫與備份目錄建立設定
    pub fn new(source_db: impl Into<PathBuf>, backup_dir: impl Into<PathBuf>) -> Self {
        Self {
            source_db: source_db.into(),
            backup_dir: backup_dir.into(),
            max_backups: DEFAULT_BACKUP_RETENTION,
        }
    }
}

/// 備份 manifest（與 `.sqlite` 同名的 `.json` 檔）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub backup_id: String,
    pub created_at_ms: u64,
    pub source_path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub checksum_md5: String,
    pub sqlite_integrity: String,
    pub schema_version: u32,
}

impl BackupManifest {
    /// 備份檔的完整路徑
    pub fn backup_path(&self, backup_dir: &Path) -> PathBuf {
        backup_dir.join(&self.file_name)
    }
}

/// 備份驗證報告
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupVerification {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub checksum_md5: String,
    pub sqlite_integrity: String,
    pub manifest_id: Option<String>,
}

/// 還原選項
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOptions {
    /// 還原前是否建立安全備份（預設 true）
    pub create_safety_backup: bool,
    /// 是否允許在偵測到 WAL/SHM/JOURNAL sidecar 時強制還原（預設 false）
    pub force: bool,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            create_safety_backup: true,
            force: false,
        }
    }
}

/// 還原報告
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored_from: PathBuf,
    pub target_db: PathBuf,
    pub safety_backup_id: Option<String>,
    pub integrity: String,
}

/// 備份管理器
#[derive(Debug)]
pub struct BackupManager {
    config: BackupConfig,
    sequence: AtomicU64,
}

impl BackupManager {
    /// 建立備份管理器
    pub fn new(config: BackupConfig) -> Self {
        Self {
            config,
            sequence: AtomicU64::new(0),
        }
    }

    /// 取得設定
    pub fn config(&self) -> &BackupConfig {
        &self.config
    }

    /// 建立一致性備份並寫入 manifest
    pub fn create_backup(&self) -> OpsResult<BackupManifest> {
        self.create_backup_with_label("backup")
    }

    /// 建立具標籤的一致性備份（例如 `pre-restore`）
    pub fn create_backup_with_label(&self, label: &str) -> OpsResult<BackupManifest> {
        let source = &self.config.source_db;
        if !source.is_file() {
            return Err(OpsError::InvalidBackup(format!(
                "來源資料庫不存在或非檔案: {}",
                source.display()
            )));
        }

        fs::create_dir_all(&self.config.backup_dir).map_err(|e| OpsError::io("建立備份目錄", e))?;

        let backup_id = self.next_backup_id(label);
        let file_name = format!("{}.sqlite", backup_id);
        let dest = self.config.backup_dir.join(&file_name);
        let partial = self
            .config
            .backup_dir
            .join(format!("{}.partial", backup_id));

        if partial.exists() {
            fs::remove_file(&partial).map_err(|e| OpsError::io("移除殘留暫存備份", e))?;
        }

        let partial_str = partial
            .to_str()
            .ok_or_else(|| OpsError::InvalidBackup("備份輸出路徑包含非 UTF-8 字元".to_string()))?;

        let snapshot_result = (|| -> OpsResult<()> {
            let conn =
                Connection::open(source).map_err(|e| OpsError::sqlite("開啟來源資料庫", e))?;
            conn.busy_timeout(Duration::from_secs(10))
                .map_err(|e| OpsError::sqlite("設定來源資料庫 busy_timeout", e))?;
            conn.execute("VACUUM INTO ?1", params![partial_str])
                .map_err(|e| OpsError::sqlite("執行 VACUUM INTO 備份", e))?;
            Ok(())
        })();

        if let Err(err) = snapshot_result {
            let _ = fs::remove_file(&partial);
            return Err(err);
        }

        let integrity = run_integrity_check(&partial)?;
        if !integrity.eq_ignore_ascii_case("ok") {
            let _ = fs::remove_file(&partial);
            return Err(OpsError::InvalidBackup(format!(
                "備份完整性檢查失敗: {}",
                integrity
            )));
        }

        sync_file(&partial)?;
        if let Err(err) = fs::rename(&partial, &dest) {
            let _ = fs::remove_file(&partial);
            return Err(OpsError::io("提交備份檔", err));
        }
        restrict_permissions(&dest)?;
        best_effort_sync_dir(&self.config.backup_dir);

        let size_bytes = fs::metadata(&dest)
            .map_err(|e| OpsError::io("讀取備份檔大小", e))?
            .len();
        let checksum_md5 = md5_file(&dest)?;
        let schema_version = read_schema_version(&dest)?;

        let manifest = BackupManifest {
            backup_id,
            created_at_ms: now_millis(),
            source_path: source.display().to_string(),
            file_name,
            size_bytes,
            checksum_md5,
            sqlite_integrity: integrity,
            schema_version,
        };
        write_manifest(&self.config.backup_dir, &manifest)?;

        info!(
            "🗄️ 備份完成: {} ({} bytes, md5={})",
            dest.display(),
            manifest.size_bytes,
            manifest.checksum_md5
        );
        Ok(manifest)
    }

    /// 列出所有備份（新到舊）
    pub fn list_backups(&self) -> OpsResult<Vec<BackupManifest>> {
        let dir = &self.config.backup_dir;
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut manifests = Vec::new();
        for entry in fs::read_dir(dir).map_err(|e| OpsError::io("列舉備份目錄", e))? {
            let entry = entry.map_err(|e| OpsError::io("讀取備份目錄項目", e))?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match fs::read(&path)
                .map_err(|e| OpsError::io("讀取備份 manifest", e))
                .and_then(|bytes| {
                    serde_json::from_slice::<BackupManifest>(&bytes)
                        .map_err(|e| OpsError::Serialization(format!("{}: {}", path.display(), e)))
                }) {
                Ok(manifest) => manifests.push(manifest),
                Err(err) => warn!("略過無效的備份 manifest {}: {}", path.display(), err),
            }
        }

        manifests.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.backup_id.cmp(&a.backup_id))
        });
        Ok(manifests)
    }

    /// 驗證指定備份檔（完整性、大小與 manifest checksum）
    pub fn verify_backup(&self, path: &Path) -> OpsResult<BackupVerification> {
        if !path.is_file() {
            return Err(OpsError::BackupNotFound(path.display().to_string()));
        }

        let integrity = run_integrity_check(path)?;
        let size_bytes = fs::metadata(path)
            .map_err(|e| OpsError::io("讀取備份檔大小", e))?
            .len();
        let checksum_md5 = md5_file(path)?;

        let manifest_path = manifest_path_for(path);
        let manifest_id = if manifest_path.is_file() {
            let bytes =
                fs::read(&manifest_path).map_err(|e| OpsError::io("讀取備份 manifest", e))?;
            let manifest: BackupManifest = serde_json::from_slice(&bytes).map_err(|e| {
                OpsError::Serialization(format!("{}: {}", manifest_path.display(), e))
            })?;

            if manifest.checksum_md5 != checksum_md5 {
                return Err(OpsError::InvalidBackup(format!(
                    "備份 checksum 不符（manifest={}, actual={}）",
                    manifest.checksum_md5, checksum_md5
                )));
            }
            if manifest.size_bytes != size_bytes {
                return Err(OpsError::InvalidBackup(format!(
                    "備份大小不符（manifest={}, actual={}）",
                    manifest.size_bytes, size_bytes
                )));
            }
            Some(manifest.backup_id)
        } else {
            None
        };

        if !integrity.eq_ignore_ascii_case("ok") {
            return Err(OpsError::InvalidBackup(format!(
                "PRAGMA integrity_check 未通過: {}",
                integrity
            )));
        }

        Ok(BackupVerification {
            path: path.to_path_buf(),
            size_bytes,
            checksum_md5,
            sqlite_integrity: integrity,
            manifest_id,
        })
    }

    /// 由指定備份還原至設定中的來源資料庫
    pub fn restore_backup(
        &self,
        backup_path: &Path,
        options: &RestoreOptions,
    ) -> OpsResult<RestoreReport> {
        let verification = self.verify_backup(backup_path)?;
        let target = &self.config.source_db;

        let sidecars = sidecar_paths(target);
        // 乾淨關機後仍可能殘留 0 bytes `-wal` 與 `-shm`（唯讀連線關閉時不會清除），
        // `-shm` 僅為共享記憶體索引，不含資料；只有非空的 `-wal` / `-journal`
        // 才代表未 checkpoint 的資料或熱日誌，必須拒絕還原。
        let existing: Vec<String> = data_sidecar_paths(target)
            .iter()
            .filter_map(|path| {
                fs::metadata(path)
                    .ok()
                    .filter(|meta| meta.len() > 0)
                    .map(|meta| format!("{} ({} bytes)", path.display(), meta.len()))
            })
            .collect();
        if !existing.is_empty() && !options.force {
            return Err(OpsError::InvalidBackup(format!(
                "偵測到 SQLite sidecar 檔案（{:?}），請先停止伺服器或使用 force 選項",
                existing
            )));
        }

        let safety_backup_id = if options.create_safety_backup && target.is_file() {
            Some(self.create_backup_with_label("pre-restore")?.backup_id)
        } else {
            None
        };

        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| OpsError::io("建立資料庫目錄", e))?;
        }

        let staged = staged_restore_path(target);
        fs::copy(backup_path, &staged).map_err(|e| OpsError::io("複製備份至暫存檔", e))?;
        sync_file(&staged)?;

        for sidecar in &sidecars {
            if sidecar.exists() {
                fs::remove_file(sidecar).map_err(|e| OpsError::io("移除 SQLite sidecar", e))?;
            }
        }

        fs::rename(&staged, target).map_err(|e| OpsError::io("提交還原資料庫", e))?;
        best_effort_sync_dir(target.parent().unwrap_or(Path::new(".")));

        let integrity = run_integrity_check(target)?;
        if !integrity.eq_ignore_ascii_case("ok") {
            return Err(OpsError::InvalidBackup(format!(
                "還原後完整性檢查失敗: {}",
                integrity
            )));
        }

        info!(
            "♻️ 已還原資料庫: {} → {} (md5={})",
            backup_path.display(),
            target.display(),
            verification.checksum_md5
        );

        Ok(RestoreReport {
            restored_from: backup_path.to_path_buf(),
            target_db: target.clone(),
            safety_backup_id,
            integrity,
        })
    }

    /// 保留最新 `keep` 份備份，刪除其餘備份與 manifest
    pub fn prune(&self, keep: usize) -> OpsResult<Vec<String>> {
        if keep == 0 {
            return Err(OpsError::InvalidBackup(
                "保留份數必須大於 0（避免刪除全部備份）".to_string(),
            ));
        }

        let manifests = self.list_backups()?;
        let mut removed = Vec::new();
        for manifest in manifests.into_iter().skip(keep) {
            let db_path = manifest.backup_path(&self.config.backup_dir);
            if db_path.exists() {
                fs::remove_file(&db_path).map_err(|e| OpsError::io("刪除過期備份", e))?;
            }
            let manifest_path = manifest_path_for(&db_path);
            if manifest_path.exists() {
                fs::remove_file(&manifest_path)
                    .map_err(|e| OpsError::io("刪除過期備份 manifest", e))?;
            }
            removed.push(manifest.backup_id);
        }
        Ok(removed)
    }

    fn next_backup_id(&self, label: &str) -> String {
        let counter = self.sequence.fetch_add(1, Ordering::Relaxed);
        let timestamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ");
        let mut candidate = format!(
            "{}-{}-{:04}-{}",
            label,
            timestamp,
            counter,
            std::process::id()
        );
        let mut suffix = 0u64;
        while self
            .config
            .backup_dir
            .join(format!("{}.sqlite", candidate))
            .exists()
        {
            suffix = suffix.saturating_add(1);
            candidate = format!(
                "{}-{}-{:04}-{}-{}",
                label,
                timestamp,
                counter,
                std::process::id(),
                suffix
            );
            if suffix > 1000 {
                break;
            }
        }
        candidate
    }
}

/// 執行 `PRAGMA integrity_check` 並回傳彙總字串
pub fn run_integrity_check(path: &Path) -> OpsResult<String> {
    if !path.is_file() {
        return Err(OpsError::BackupNotFound(path.display().to_string()));
    }

    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| OpsError::sqlite("開啟資料庫進行完整性檢查", e))?;
    let mut stmt = conn
        .prepare("PRAGMA integrity_check;")
        .map_err(|e| OpsError::sqlite("準備 integrity_check", e))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| OpsError::sqlite("執行 integrity_check", e))?;

    let mut messages = Vec::new();
    for row in rows {
        messages.push(row.map_err(|e| OpsError::sqlite("讀取 integrity_check 結果", e))?);
    }

    if messages.is_empty() {
        return Ok("ok".to_string());
    }
    if messages.iter().all(|message| message == "ok") {
        return Ok("ok".to_string());
    }
    Ok(messages.join("; "))
}

fn read_schema_version(path: &Path) -> OpsResult<u32> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| OpsError::sqlite("開啟備份讀取 schema_version", e))?;
    let version: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|e| OpsError::sqlite("讀取 user_version", e))?;
    Ok(u32::try_from(version).unwrap_or(0))
}

fn md5_file(path: &Path) -> OpsResult<String> {
    let mut file = File::open(path).map_err(|e| OpsError::io("開啟備份檔計算 checksum", e))?;
    let mut context = md5::Context::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| OpsError::io("讀取備份檔計算 checksum", e))?;
        if read == 0 {
            break;
        }
        context.consume(&buffer[..read]);
    }
    Ok(format!("{:x}", context.compute()))
}

fn write_manifest(dir: &Path, manifest: &BackupManifest) -> OpsResult<()> {
    let final_path = dir.join(format!("{}.manifest.json", manifest.backup_id));
    let temp_path = dir.join(format!("{}.manifest.json.partial", manifest.backup_id));
    let bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| OpsError::Serialization(e.to_string()))?;
    fs::write(&temp_path, bytes).map_err(|e| OpsError::io("寫入備份 manifest", e))?;
    sync_file(&temp_path)?;
    fs::rename(&temp_path, &final_path).map_err(|e| OpsError::io("提交備份 manifest", e))?;
    restrict_permissions(&final_path)?;
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> OpsResult<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)
        .map_err(|e| OpsError::io("讀取備份檔權限", e))?
        .permissions();
    permissions.set_mode(0o600);
    fs::set_permissions(path, permissions).map_err(|e| OpsError::io("收緊備份檔權限", e))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> OpsResult<()> {
    Ok(())
}

fn manifest_path_for(backup_path: &Path) -> PathBuf {
    backup_path.with_extension("manifest.json")
}

fn staged_restore_path(target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| {
            let mut name = name.to_os_string();
            name.push(".restore-partial");
            name
        })
        .unwrap_or_else(|| "ardor.sqlite.restore-partial".into());
    target.with_file_name(file_name)
}

fn sidecar_paths(target: &Path) -> [PathBuf; 3] {
    let with_suffix = |suffix: &str| {
        let mut value = target.as_os_str().to_os_string();
        value.push(suffix);
        PathBuf::from(value)
    };
    [
        with_suffix("-wal"),
        with_suffix("-shm"),
        with_suffix("-journal"),
    ]
}

/// 可能承載未落盤資料的 sidecar（不含純索引的 `-shm`）
fn data_sidecar_paths(target: &Path) -> [PathBuf; 2] {
    let with_suffix = |suffix: &str| {
        let mut value = target.as_os_str().to_os_string();
        value.push(suffix);
        PathBuf::from(value)
    };
    [with_suffix("-wal"), with_suffix("-journal")]
}

fn sync_file(path: &Path) -> OpsResult<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| OpsError::io("開啟檔案進行 fsync", e))?;
    file.sync_all()
        .map_err(|e| OpsError::io("同步檔案至磁碟", e))
}

fn best_effort_sync_dir(dir: &Path) {
    match File::open(dir) {
        Ok(handle) => {
            if let Err(err) = handle.sync_all() {
                warn!("目錄 fsync 失敗（可忽略）: {}: {}", dir.display(), err);
            }
        }
        Err(err) => {
            warn!(
                "開啟目錄進行 fsync 失敗（可忽略）: {}: {}",
                dir.display(),
                err
            );
        }
    }
}

fn now_millis() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use tempfile::tempdir;

    fn open_storage(db_dir: &Path) -> PersistenceStorage {
        PersistenceStorage::open(&StorageConfig::new(db_dir)).expect("開啟儲存實例失敗")
    }

    fn create_account(db_dir: &Path, username: &str) {
        let storage = open_storage(db_dir);
        storage
            .account_store()
            .create_account(username, "secret123", "test@example.com")
            .expect("建立帳號失敗");
        storage.flush_sync().expect("刷盤失敗");
    }

    #[test]
    fn test_backup_verify_restore_roundtrip() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_dir = dir.path().join("db");
        create_account(&db_dir, "alice");

        let config = BackupConfig::new(db_dir.join("ardor.sqlite"), dir.path().join("backups"));
        let manager = BackupManager::new(config.clone());
        let manifest = manager.create_backup().expect("建立備份失敗");

        assert!(config.backup_dir.join(&manifest.file_name).is_file());
        assert_eq!(manifest.sqlite_integrity, "ok");
        assert_eq!(manifest.checksum_md5.len(), 32);
        assert!(manifest.size_bytes > 0);

        let verification = manager
            .verify_backup(&manifest.backup_path(&config.backup_dir))
            .expect("驗證備份失敗");
        assert_eq!(
            verification.manifest_id.as_deref(),
            Some(manifest.backup_id.as_str())
        );

        // 備份後新增資料，還原後應消失
        create_account(&db_dir, "bob");
        {
            let storage = open_storage(&db_dir);
            assert!(
                storage
                    .account_store()
                    .account_exists("bob")
                    .expect("查詢失敗")
            );
        }

        let report = manager
            .restore_backup(
                &manifest.backup_path(&config.backup_dir),
                &RestoreOptions::default(),
            )
            .expect("還原備份失敗");
        assert_eq!(report.integrity, "ok");
        assert!(
            report.safety_backup_id.is_some(),
            "應建立 pre-restore 安全備份"
        );

        let storage = open_storage(&db_dir);
        let accounts = storage.account_store();
        assert!(accounts.account_exists("alice").expect("查詢失敗"));
        assert!(!accounts.account_exists("bob").expect("查詢失敗"));
    }

    #[test]
    fn test_restore_refuses_without_force_when_sidecar_exists() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_dir = dir.path().join("db");
        create_account(&db_dir, "alice");

        let config = BackupConfig::new(db_dir.join("ardor.sqlite"), dir.path().join("backups"));
        let manager = BackupManager::new(config.clone());
        let manifest = manager.create_backup().expect("建立備份失敗");

        let wal = sidecar_paths(&config.source_db)[0].clone();
        fs::write(&wal, b"stale-wal").expect("建立測試 sidecar 失敗");

        let err = manager
            .restore_backup(
                &manifest.backup_path(&config.backup_dir),
                &RestoreOptions::default(),
            )
            .expect_err("存在 sidecar 時應拒絕還原");
        assert!(matches!(err, OpsError::InvalidBackup(_)));

        let forced = manager
            .restore_backup(
                &manifest.backup_path(&config.backup_dir),
                &RestoreOptions {
                    create_safety_backup: false,
                    force: true,
                },
            )
            .expect("force 還原應成功");
        assert_eq!(forced.integrity, "ok");
        assert!(!wal.exists(), "還原後應清除 stale WAL");
    }

    #[test]
    fn test_verify_detects_checksum_mismatch() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_dir = dir.path().join("db");
        create_account(&db_dir, "alice");

        let config = BackupConfig::new(db_dir.join("ardor.sqlite"), dir.path().join("backups"));
        let manager = BackupManager::new(config.clone());
        let manifest = manager.create_backup().expect("建立備份失敗");
        let backup_path = manifest.backup_path(&config.backup_dir);

        let mut bytes = fs::read(&backup_path).expect("讀取備份失敗");
        bytes.extend_from_slice(b"tampered");
        fs::write(&backup_path, bytes).expect("竄改備份失敗");

        let err = manager
            .verify_backup(&backup_path)
            .expect_err("checksum 不符應驗證失敗");
        assert!(matches!(err, OpsError::InvalidBackup(_)));
    }

    #[test]
    fn test_prune_keeps_newest_backups_and_rejects_zero() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_dir = dir.path().join("db");
        create_account(&db_dir, "alice");

        let config = BackupConfig::new(db_dir.join("ardor.sqlite"), dir.path().join("backups"));
        let manager = BackupManager::new(config.clone());
        for _ in 0..3 {
            manager.create_backup().expect("建立備份失敗");
        }
        assert_eq!(manager.list_backups().expect("列出備份失敗").len(), 3);

        let removed = manager.prune(2).expect("清理備份失敗");
        assert_eq!(removed.len(), 1);
        assert_eq!(manager.list_backups().expect("列出備份失敗").len(), 2);

        let err = manager.prune(0).expect_err("保留 0 份應被拒絕");
        assert!(matches!(err, OpsError::InvalidBackup(_)));
    }
}
