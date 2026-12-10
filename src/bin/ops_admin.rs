//! ArdorUO 營運工具（備份／審計／回檔）
//!
//! 用法：
//! ```text
//! cargo run --bin ops_admin -- backup [--keep N]
//! cargo run --bin ops_admin -- list
//! cargo run --bin ops_admin -- verify <backup.sqlite>
//! cargo run --bin ops_admin -- restore <backup.sqlite> [--force] [--no-safety]
//! cargo run --bin ops_admin -- prune <keep>
//! cargo run --bin ops_admin -- audit-tail [--limit N] [--account NAME] [--since MS]
//! cargo run --bin ops_admin -- audit-verify
//! cargo run --bin ops_admin -- snapshot-account <username>
//! cargo run --bin ops_admin -- snapshot-entity <entity_id>
//! cargo run --bin ops_admin -- cleanup-orphan-components
//! cargo run --bin ops_admin -- rollback-account <username> --as-of <ms|RFC3339>
//! cargo run --bin ops_admin -- rollback-entity <entity_id> --as-of <ms|RFC3339>
//! ```
//! 所有子命令皆支援 `--settings <path>`，預設讀取 `settings.toml`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ardor_uo::infra::config::Config;
use ardor_uo::persistence::audit_log::{
    AccountAuditSnapshot, AuditAction, AuditLog, AuditLogConfig, AuditRecord, read_records_in_dir,
    verify_chain,
};
use ardor_uo::persistence::ops::backup::{BackupConfig, BackupManager, RestoreOptions};
use ardor_uo::persistence::ops::error::OpsError;
use ardor_uo::persistence::ops::rollback::{
    apply_account_rollback, apply_entity_rollback, plan_account_rollback, plan_entity_rollback,
    validate_account_plan, validate_entity_plan,
};
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};

const DEFAULT_SETTINGS: &str = "settings.toml";
const VALUE_FLAGS: &[&str] = &[
    "settings", "keep", "as-of", "actor", "limit", "account", "since",
];

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("❌ {}", err);
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args(std::env::args().skip(1))?;
    let Some(command) = args.positional.first().map(String::as_str) else {
        print_usage();
        return Err("缺少子命令".into());
    };

    let settings_path = args
        .value("settings")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SETTINGS));
    let config = load_config(&settings_path)?;
    let storage_config = StorageConfig::from(&config.database);
    let audit_dir = config
        .operations
        .audit_log_path_buf()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("database/audit"));
    let backup_manager = BackupManager::new(BackupConfig {
        source_db: storage_config.sqlite_path(),
        backup_dir: config.operations.backup_dir_path(),
        max_backups: config.operations.backup_retention.max(1),
    });

    match command {
        "backup" => cmd_backup(&backup_manager, &args)?,
        "list" => cmd_list(&backup_manager)?,
        "verify" => cmd_verify(&backup_manager, &args)?,
        "restore" => cmd_restore(&config, &backup_manager, &args)?,
        "prune" => cmd_prune(&backup_manager, &args)?,
        "audit-tail" => cmd_audit_tail(&audit_dir, &args)?,
        "audit-verify" => cmd_audit_verify(&audit_dir)?,
        "snapshot-account" => cmd_snapshot_account(&config, &storage_config, &args)?,
        "snapshot-entity" => cmd_snapshot_entity(&config, &storage_config, &args)?,
        "cleanup-orphan-components" => cmd_cleanup_orphan_components(&storage_config)?,
        "rollback-account" => cmd_rollback_account(&config, &storage_config, &audit_dir, &args)?,
        "rollback-entity" => cmd_rollback_entity(&config, &storage_config, &audit_dir, &args)?,
        other => {
            print_usage();
            return Err(format!("未知子命令: {}", other).into());
        }
    }

    Ok(())
}

fn print_usage() {
    eprintln!(
        "用法:
  ops_admin backup [--keep N] [--settings PATH]
  ops_admin list [--settings PATH]
  ops_admin verify <backup.sqlite> [--settings PATH]
  ops_admin restore <backup.sqlite> [--force] [--no-safety] [--settings PATH]
  ops_admin prune <keep> [--settings PATH]
  ops_admin audit-tail [--limit N] [--account NAME] [--since MS] [--settings PATH]
  ops_admin audit-verify [--settings PATH]
  ops_admin snapshot-account <username> [--settings PATH]
  ops_admin snapshot-entity <entity_id> [--settings PATH]
  ops_admin cleanup-orphan-components [--settings PATH]
  ops_admin rollback-account <username> --as-of <ms|RFC3339> [--settings PATH]
  ops_admin rollback-entity <entity_id> --as-of <ms|RFC3339> [--settings PATH]"
    );
}

fn cmd_backup(manager: &BackupManager, args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let manifest = manager.create_backup()?;
    println!("✅ 備份完成: {}", manifest.backup_id);
    println!(
        "   檔案: {}",
        manager
            .config()
            .backup_dir
            .join(&manifest.file_name)
            .display()
    );
    println!("   大小: {} bytes", manifest.size_bytes);
    println!("   MD5 : {}", manifest.checksum_md5);
    println!("   完整性: {}", manifest.sqlite_integrity);

    let keep = match args.value("keep") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|e| format!("--keep 必須為正整數: {}", e))?,
        None => manager.config().max_backups.max(1),
    };
    prune_backups(manager, keep)?;
    Ok(())
}

fn cmd_list(manager: &BackupManager) -> Result<(), Box<dyn std::error::Error>> {
    let manifests = manager.list_backups()?;
    if manifests.is_empty() {
        println!("（尚無備份）");
        return Ok(());
    }
    println!(
        "{:<40} {:>12} {:<32} CREATED_AT_MS",
        "BACKUP ID", "SIZE", "MD5"
    );
    for manifest in manifests {
        println!(
            "{:<40} {:>12} {:<32} {}",
            manifest.backup_id, manifest.size_bytes, manifest.checksum_md5, manifest.created_at_ms
        );
    }
    Ok(())
}

fn cmd_verify(manager: &BackupManager, args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let path = args.require_positional(1, "verify 需要備份檔路徑")?;
    let verification = manager.verify_backup(Path::new(path))?;
    println!("✅ 備份驗證通過: {}", verification.path.display());
    println!("   大小: {} bytes", verification.size_bytes);
    println!("   MD5 : {}", verification.checksum_md5);
    println!("   完整性: {}", verification.sqlite_integrity);
    match verification.manifest_id {
        Some(id) => println!("   Manifest: {}", id),
        None => println!("   Manifest: （無，僅驗證檔案本體）"),
    }
    Ok(())
}

fn cmd_restore(
    config: &Config,
    manager: &BackupManager,
    args: &Args,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = args.require_positional(1, "restore 需要備份檔路徑")?;
    let options = RestoreOptions {
        create_safety_backup: !args.has("no-safety"),
        force: args.has("force"),
    };
    let report = manager.restore_backup(Path::new(path), &options)?;
    println!("✅ 還原完成: {}", report.target_db.display());
    println!("   來源: {}", report.restored_from.display());
    println!("   完整性: {}", report.integrity);
    match &report.safety_backup_id {
        Some(id) => println!("   安全備份: {}", id),
        None => println!("   安全備份: （未建立）"),
    }

    let audit = open_audit_log(config)?;
    emit(
        &audit,
        AuditAction::BackupRestored {
            backup_id: report
                .restored_from
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            backup_path: report.restored_from.display().to_string(),
            target_path: report.target_db.display().to_string(),
            safety_backup: report.safety_backup_id.clone(),
        },
    );
    audit.flush_blocking()?;
    Ok(())
}

fn cmd_prune(manager: &BackupManager, args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let keep = match args
        .positional
        .get(1)
        .map(String::as_str)
        .or_else(|| args.value("keep"))
    {
        Some(value) => value
            .parse::<usize>()
            .map_err(|e| format!("保留份數必須為正整數: {}", e))?,
        None => manager.config().max_backups.max(1),
    };
    prune_backups(manager, keep)?;
    Ok(())
}

fn prune_backups(manager: &BackupManager, keep: usize) -> Result<(), Box<dyn std::error::Error>> {
    let removed = manager.prune(keep)?;
    if removed.is_empty() {
        println!("🧹 無過期備份需要清理（保留 {} 份）", keep);
    } else {
        println!("🧹 已清理 {} 份過期備份: {:?}", removed.len(), removed);
    }
    Ok(())
}

fn cmd_audit_tail(audit_dir: &Path, args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let records = read_records_in_dir(audit_dir)?;
    let account = args.value("account");
    let since = match args.value("since") {
        Some(value) => Some(
            value
                .parse::<u64>()
                .map_err(|e| format!("--since 必須為 epoch 毫秒: {}", e))?,
        ),
        None => None,
    };
    let limit = match args.value("limit") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|e| format!("--limit 必須為正整數: {}", e))?,
        None => 20,
    };

    let filtered: Vec<&AuditRecord> = records
        .iter()
        .filter(|record| account.is_none_or(|name| record.action.accounts().contains(&name)))
        .filter(|record| since.is_none_or(|value| record.timestamp_ms >= value))
        .collect();

    let start = filtered.len().saturating_sub(limit);
    for record in &filtered[start..] {
        println!("{}", serde_json::to_string_pretty(record)?);
    }
    println!("（顯示 {}/{} 筆）", filtered.len() - start, filtered.len());
    Ok(())
}

fn cmd_audit_verify(audit_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let records = read_records_in_dir(audit_dir)?;
    let verification = verify_chain(&records)?;
    println!("✅ 審計雜湊鏈驗證通過");
    println!("   記錄數: {}", verification.record_count);
    println!("   首筆 seq: {:?}", verification.first_seq);
    println!("   末筆 seq: {:?}", verification.last_seq);
    Ok(())
}

fn cmd_snapshot_account(
    config: &Config,
    storage_config: &StorageConfig,
    args: &Args,
) -> Result<(), Box<dyn std::error::Error>> {
    let username = args.require_positional(1, "snapshot-account 需要帳號名稱")?;
    let storage = PersistenceStorage::open(storage_config)?;
    let account = storage.account_store().get_account(username)?;
    let snapshot = AccountAuditSnapshot::from_account(&account);

    let audit = open_audit_log(config)?;
    emit(
        &audit,
        AuditAction::AccountStateSnapshot {
            account: username.to_string(),
            snapshot,
        },
    );
    audit.flush_blocking()?;

    println!("✅ 已記錄帳號快照: {}", username);
    Ok(())
}

fn cmd_snapshot_entity(
    config: &Config,
    storage_config: &StorageConfig,
    args: &Args,
) -> Result<(), Box<dyn std::error::Error>> {
    let entity_id = args.require_u64(1, "snapshot-entity 需要實體 ID")?;
    let storage = PersistenceStorage::open(storage_config)?;
    let data = storage.entity_store().load_entity_data(entity_id)?;

    let audit = open_audit_log(config)?;
    emit(&audit, AuditAction::EntityStateSnapshot { entity_id, data });
    audit.flush_blocking()?;

    println!("✅ 已記錄實體快照: {}", entity_id);
    Ok(())
}

fn cmd_cleanup_orphan_components(
    storage_config: &StorageConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let storage = PersistenceStorage::open(storage_config)?;
    let removed = storage.create_entity_repository().delete_orphan_components()?;
    storage.flush_sync()?;

    println!("✅ 已清除 {} 筆孤兒實體組件資料", removed);
    Ok(())
}

fn cmd_rollback_account(
    config: &Config,
    storage_config: &StorageConfig,
    audit_dir: &Path,
    args: &Args,
) -> Result<(), Box<dyn std::error::Error>> {
    let username = args.require_positional(1, "rollback-account 需要帳號名稱")?;
    let as_of_ms = parse_as_of(args.require_value("as-of", "rollback-account 需要 --as-of")?)?;

    let records = read_records_in_dir(audit_dir)?;
    let plan = plan_account_rollback(&records, username, as_of_ms).ok_or_else(|| {
        OpsError::InvalidRollback(format!(
            "帳號 {} 在 {} 之前沒有可用審計快照，拒絕回檔",
            username, as_of_ms
        ))
    })?;

    validate_account_plan(&plan)?;
    let storage = PersistenceStorage::open(storage_config)?;
    let changes = apply_account_rollback(storage.account_store().as_ref(), &plan)?;
    storage.flush_sync()?;

    let audit = open_audit_log(config)?;
    emit(
        &audit,
        AuditAction::AccountStateRolledBack {
            account: plan.account.clone(),
            snapshot: plan.snapshot.clone(),
            as_of_ms,
            source_seq: plan.source_seq,
        },
    );
    audit.flush_blocking()?;

    if changes.is_empty() {
        println!(
            "ℹ️ 帳號 {} 已與 seq={} 快照一致，未變更",
            username, plan.source_seq
        );
    } else {
        println!(
            "✅ 帳號 {} 已回檔至 seq={}，變更欄位: {:?}",
            username, plan.source_seq, changes
        );
    }
    Ok(())
}

fn cmd_rollback_entity(
    config: &Config,
    storage_config: &StorageConfig,
    audit_dir: &Path,
    args: &Args,
) -> Result<(), Box<dyn std::error::Error>> {
    let entity_id = args.require_u64(1, "rollback-entity 需要實體 ID")?;
    let as_of_ms = parse_as_of(args.require_value("as-of", "rollback-entity 需要 --as-of")?)?;

    let records = read_records_in_dir(audit_dir)?;
    let plan = plan_entity_rollback(&records, entity_id, as_of_ms).ok_or_else(|| {
        OpsError::InvalidRollback(format!(
            "實體 {} 在 {} 之前沒有可用審計快照，拒絕回檔",
            entity_id, as_of_ms
        ))
    })?;

    validate_entity_plan(&plan)?;
    let storage = PersistenceStorage::open(storage_config)?;
    apply_entity_rollback(storage.entity_store().as_ref(), &plan)?;
    storage.flush_sync()?;

    let audit = open_audit_log(config)?;
    emit(
        &audit,
        AuditAction::EntityStateRolledBack {
            entity_id,
            data: plan.data.clone(),
            as_of_ms,
            source_seq: plan.source_seq,
        },
    );
    audit.flush_blocking()?;

    println!(
        "✅ 實體 {} 已回檔至 seq={} (version={})",
        entity_id, plan.source_seq, plan.data.version
    );
    Ok(())
}

fn open_audit_log(config: &Config) -> Result<AuditLog, Box<dyn std::error::Error>> {
    let audit_config = AuditLogConfig::new(config.operations.audit_log_path_buf())
        .with_queue_capacity(config.operations.audit_queue_capacity);
    Ok(AuditLog::open(audit_config)?)
}

fn emit(audit: &AuditLog, action: AuditAction) {
    if let Err(err) = audit.emit("ops_admin", action) {
        eprintln!("⚠️ 審計事件寫入失敗: {}", err);
    }
}

fn load_config(path: &Path) -> Result<Config, Box<dyn std::error::Error>> {
    Config::try_load(path).map_err(|e| std::io::Error::other(e).into())
}

fn parse_as_of(value: &str) -> Result<u64, Box<dyn std::error::Error>> {
    if let Ok(ms) = value.parse::<u64>() {
        return Ok(ms);
    }
    let parsed = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|e| format!("無法解析 --as-of '{}': {}", value, e))?;
    u64::try_from(parsed.timestamp_millis())
        .map_err(|_| format!("--as-of '{}' 早於 epoch", value).into())
}

#[derive(Debug)]
struct Args {
    positional: Vec<String>,
    flags: HashMap<String, Option<String>>,
}

impl Args {
    fn has(&self, flag: &str) -> bool {
        self.flags.contains_key(flag)
    }

    fn value(&self, flag: &str) -> Option<&str> {
        self.flags.get(flag).and_then(|value| value.as_deref())
    }

    fn require_value(&self, flag: &str, message: &str) -> Result<&str, Box<dyn std::error::Error>> {
        self.value(flag).ok_or_else(|| message.into())
    }

    fn require_positional(
        &self,
        index: usize,
        message: &str,
    ) -> Result<&str, Box<dyn std::error::Error>> {
        self.positional
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| message.into())
    }

    fn require_u64(&self, index: usize, message: &str) -> Result<u64, Box<dyn std::error::Error>> {
        let raw = self.require_positional(index, message)?;
        raw.parse::<u64>()
            .map_err(|e| format!("{}: {}", message, e).into())
    }
}

fn parse_args(raw: impl Iterator<Item = String>) -> Result<Args, Box<dyn std::error::Error>> {
    let items: Vec<String> = raw.collect();
    let mut positional = Vec::new();
    let mut flags = HashMap::new();
    let mut index = 0;

    while index < items.len() {
        let item = &items[index];
        if let Some(flag) = item.strip_prefix("--") {
            if flag.is_empty() {
                return Err("無效的空旗標".into());
            }
            if let Some((name, value)) = flag.split_once('=') {
                flags.insert(name.to_string(), Some(value.to_string()));
                index += 1;
                continue;
            }
            if VALUE_FLAGS.contains(&flag) {
                let Some(value) = items.get(index + 1) else {
                    return Err(format!("旗標 --{} 缺少值", flag).into());
                };
                if value.starts_with("--") {
                    return Err(format!("旗標 --{} 缺少值", flag).into());
                }
                flags.insert(flag.to_string(), Some(value.clone()));
                index += 2;
            } else {
                flags.insert(flag.to_string(), None);
                index += 1;
            }
        } else {
            positional.push(item.clone());
            index += 1;
        }
    }

    Ok(Args { positional, flags })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> Args {
        parse_args(raw.iter().map(|value| value.to_string())).expect("解析參數失敗")
    }

    #[test]
    fn test_parse_args_mixed_flags_and_positionals() {
        let parsed = args(&["backup", "--keep", "3", "--force", "--settings=x.toml"]);
        assert_eq!(parsed.positional, vec!["backup".to_string()]);
        assert_eq!(parsed.value("keep"), Some("3"));
        assert!(parsed.has("force"));
        assert_eq!(parsed.value("settings"), Some("x.toml"));
    }

    #[test]
    fn test_parse_args_rejects_missing_value() {
        let err = parse_args(
            ["rollback-account", "alice", "--as-of"]
                .iter()
                .map(|v| v.to_string()),
        )
        .expect_err("缺少旗標值應失敗");
        assert!(err.to_string().contains("--as-of"));
    }

    #[test]
    fn test_parse_as_of_accepts_millis_and_rfc3339() {
        assert_eq!(
            parse_as_of("1700000000000").expect("毫秒解析失敗"),
            1_700_000_000_000
        );
        assert_eq!(
            parse_as_of("2023-11-14T22:13:20Z").expect("RFC3339 解析失敗"),
            1_700_000_000_000
        );
        assert!(parse_as_of("not-a-time").is_err());
    }
}
