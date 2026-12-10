# ArdorUO 營運工具指南（備份／審計／定向回檔）

本文件對應 `src/bin/ops_admin.rs`、`src/persistence/audit_log.rs` 與 `src/persistence/ops/`。所有操作都以 `settings.toml` 為設定來源。

> **安全原則**：備份可在伺服器運行中執行；**還原、快照與回檔前請先停止伺服器**，避免多個 SQLite／審計寫入者交錯。

---

## 1. 設定

```toml
[database]
path = "database/ardor_data.db"   # 目錄；實際檔案為 ardor.sqlite

[operations]
backup_dir = "database/backups"
audit_log_path = "database/audit/audit.jsonl"
backup_retention = 14
audit_queue_capacity = 1024
```

| 欄位 | 說明 |
|---|---|
| `backup_dir` | 備份檔與 manifest 輸出目錄。 |
| `audit_log_path` | 作用中審計檔；輪替檔會放在同目錄。 |
| `backup_retention` | `backup` / `prune` 的預設保留份數。 |
| `audit_queue_capacity` | 審計有界佇列容量；佇列滿時事件會被丟棄並記錄錯誤。 |

所有子命令都支援 `--settings <path>`，預設 `settings.toml`。

---

## 2. 備份

### 2.1 建立備份

```bash
cargo run --bin ops_admin -- backup
cargo run --bin ops_admin -- backup --keep 7
cargo run --bin ops_admin -- backup --settings /path/to/settings.toml
```

行為：

- 以 SQLite `VACUUM INTO` 建立一致性單檔快照，不阻塞一般寫入者。
- 先寫入暫存檔，通過 `PRAGMA integrity_check` 後才改名提交。
- 產生同名 `.json` manifest，內含 `backup_id`、`created_at_ms`、`size_bytes`、`checksum_md5`、`sqlite_integrity`、`schema_version`。
- 預設依 `backup_retention` 清理舊備份；`--keep N` 可覆寫。

### 2.2 列出與驗證

```bash
cargo run --bin ops_admin -- list
cargo run --bin ops_admin -- verify database/backups/<backup>.sqlite
```

`verify` 會檢查檔案大小、MD5、`PRAGMA integrity_check`，若存在 manifest 也會比對 `backup_id`。沒有 manifest 時只驗證檔案本體。

### 2.3 還原

```bash
cargo run --bin ops_admin -- restore database/backups/<backup>.sqlite
cargo run --bin ops_admin -- restore <backup> --no-safety
cargo run --bin ops_admin -- restore <backup> --force
```

行為：

- 預設先建立 `pre-restore` 安全備份，再覆寫目標資料庫。
- 若偵測到**非空**的 `-wal` 或 `-journal` sidecar，預設**拒絕還原**，避免覆寫尚未 checkpoint 的資料；空的 sidecar 與 `-shm` 不視為未完成寫入，還原時會被清理。
- `--force` 可略過上述 sidecar 防護；`--no-safety` 可停用還原前安全備份。兩者都應只在確認風險後使用。
- 還原完成後會寫入 `BackupRestored` 審計事件。

### 2.4 保留策略

```bash
cargo run --bin ops_admin -- prune 14
```

保留最新 N 份備份，刪除其餘備份與 manifest。

---

## 3. 審計日誌

### 3.1 格式與保證

- Append-only JSONL，每行一筆 `AuditRecord`。
- 有界佇列 + 專屬寫入執行緒；呼叫端只做非阻塞派發。
- 每筆記錄包含 `seq`、`prev_hash`、`entry_hash`，形成 MD5 雜湊鏈。
- 單檔超過 64 MiB 會輪替為 `audit.<timestamp>.jsonl`；讀取時會依序還原。
- 雜湊鏈可偵測竄改與斷鏈，但**不是密碼學簽章**。
- 同一審計檔只允許**單一寫入者**：目前由 `ops_admin` 寫入；未來伺服器接入事件審計後，仍須確保同一檔案只有一個寫入者。

### 3.2 查詢與驗證

```bash
cargo run --bin ops_admin -- audit-tail
cargo run --bin ops_admin -- audit-tail --limit 50
cargo run --bin ops_admin -- audit-tail --account alice
cargo run --bin ops_admin -- audit-tail --since 1700000000000
cargo run --bin ops_admin -- audit-verify
```

- `--since` 使用 epoch 毫秒；`--limit` 預設 20 筆。
- `audit-verify` 會檢查序號連續性、`prev_hash` 與 `entry_hash`；失敗即代表檔案毀損或被修改。

### 3.3 毀損處理

若程序在寫入途中崩潰，最後一行可能不完整。`AuditLog::open` 會 Fail-Closed 拒絕繼續寫入。處理方式：

1. 先執行 `audit-verify` 確認問題行。
2. 停止所有寫入者。
3. 人工截斷毀損的最後一行（或從備份還原審計檔）。
4. 重新執行 `audit-verify`，確認通過後再啟動伺服器。

---

## 4. 快照與定向回檔

### 4.1 建立快照

```bash
cargo run --bin ops_admin -- snapshot-account alice
cargo run --bin ops_admin -- snapshot-entity 12345
```

快照會寫入審計日誌：

- 帳號快照只保留非機密欄位（不含密碼雜湊、會話金鑰）。
- 實體快照保留 `EntityData`（含組件 BLOB）。
- 快照是後續定向回檔的**唯一依據**；沒有快照就無法回檔。

### 4.2 執行回檔

```bash
cargo run --bin ops_admin -- rollback-account alice --as-of 1700000000000
cargo run --bin ops_admin -- rollback-account alice --as-of 2023-11-14T22:13:20Z
cargo run --bin ops_admin -- rollback-entity 12345 --as-of 1700000000000
```

行為：

- `--as-of` 接受 epoch 毫秒或 RFC3339。
- 會尋找 `as-of` 之前**最後一筆**對應快照，產生回檔計畫並驗證。
- 找不到快照時 **Fail-Closed**，拒絕回檔。
- 套用後會刷盤並寫入 `AccountStateRolledBack` / `EntityStateRolledBack` 審計事件。
- 實體回檔會還原快照中的 `version` 與組件資料。

### 4.3 建議流程

```bash
# 1. 停止伺服器
# 2. 先備份目前狀態
cargo run --bin ops_admin -- backup

# 3. 建立或確認快照存在
cargo run --bin ops_admin -- snapshot-account alice

# 4. 驗證審計鏈
cargo run --bin ops_admin -- audit-verify

# 5. 執行定向回檔
cargo run --bin ops_admin -- rollback-account alice --as-of 2026-11-28T12:00:00Z

# 6. 重新啟動伺服器
```

---

## 5. 目前限制

- 交易、掉落、管理指令等**遊戲事件尚未自動寫入審計日誌**；目前需由營運流程手動建立帳號／實體快照。
- `ops_admin` 與伺服器不可同時寫入同一審計檔。
- 備份只涵蓋 SQLite 主檔；舊版 Sled 目錄不會被納入。
- `restore --force` 可能覆寫未完成 WAL 的資料庫，僅在確認 sidecar 可捨棄時使用。

---

## 6. 相關文件

- [`PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)：資料庫路徑、Schema 與舊 Sled 資料匯入。
- [`DEVELOPMENT_PROGRESS.md`](../../ardor-uo-server/DEVELOPMENT_PROGRESS.md)：P3-1 完成範圍與後續工作。
