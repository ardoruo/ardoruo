# 持久化層 SQLite (WAL) 遷移與舊 Sled 資料處理指南

本專案已完成將帳號（`AccountStore`）、任務（`QuestStore`）、實體與增量存檔（`EntityStore` / `IncrementalSaveManager`）全面切換至 SQLite（WAL 模式、`synchronous = NORMAL`、`busy_timeout = 5000`、`foreign_keys = ON`）的遷移，並已從 `Cargo.toml` 與主動建置目標移除 `sled` 依賴。

> 備份、還原、審計與定向回檔請見 [`OPERATIONS.md`](../operations/OPERATIONS.md)。

---

## 1. 資料庫路徑與目前現場檢查結果

- 依據 `settings.toml`（`[database] path = "database/ardor_data.db"`）與 `StorageConfig::sqlite_path()`：
  - **舊版 Sled 目錄**：位於 `database/ardor_data.db/`（包含 `conf`、`db`、`blobs/`、`snap.*`）。
  - **新版 SQLite 檔案**：位於 `database/ardor_data.db/ardor.sqlite`（搭配 `-wal` 與 `-shm` 側車檔）。
- 由於路徑結構相容且不主動覆寫舊檔，**既有 `database/ardor_data.db/` 內的 Sled 檔案目前仍完整保留**；現場檢視舊 `database/ardor_data.db/db` 僅含開發期 `entity:*` 鍵值，無 `account:*` 或 `quest:player:*` 資料。

---

## 2. 新舊儲存結構對照

| 領域 | 舊 Sled Key / Value 格式 | 新 SQLite 資料表 |
|---|---|---|
| 帳號與角色 | `account:<username>`（UTF-8 JSON：`AccountData` 含 `characters`） | `accounts` + `characters`（`account_username` 外鍵級聯） |
| 實體與組件 | `entity:<u64>`（UTF-8 JSON：`EntityData` 含 `HashMap<String, Vec<u8>>` bincode） | `entities`（`entity_id`, `last_modified`, `version`）+ `entity_components`（`component_name`, `data BLOB`） |
| 任務進度與統計 | `quest:player:<u32>`（`bincode` 二進位編碼：`QuestPlayerData`） | `quest_players` + `quest_progress` + `quest_completion_stats` + `quest_period_completions` |

---

## 3. 處理既有 `database/ardor_data.db` 的兩種作法

### 選項 A：全新啟動（無需保留舊開發測試實體，推薦）

若不需保留舊開發期測試資料，建議先備份再清空或封存舊 Sled 檔案，避免混淆：

```bash
# 1. 停止執行中的 ardor-uo 伺服器後，備份舊 Sled 目錄
mv database/ardor_data.db database/ardor_data.db.sled.bak
mkdir -p database/ardor_data.db

# 2. 若需建立管理員或測試帳號，使用現有 CLI 寫入新的 SQLite
cargo run --bin account_admin -- ./database/ardor_data.db <username> <password> [email]
```

### 選項 B：一次性離線匯出／匯入舊 Sled 資料

若需要從舊 `database/ardor_data.db` 保留帳號、實體或任務資料，請於暫存工作區執行一次性離線遷移：

1. **從仍保留 `sled` 的最後一個提交匯出為中繼 JSONL**
   ```bash
   # 先確認最後保留 sled 的提交（現行紀錄為 ac12690，若歷史改寫可先查詢）
   git log --grep="step 3b" -n 1 --oneline

   # 於獨立 worktree 檢出該提交（仍含 sled 0.34）
   git worktree add ../ardor-sled-export ac12690
   ```
   在暫存二進位或測試程式中以 `sled::open("database/ardor_data.db")` 掃描並轉寫為 JSON Lines（每行一筆 JSON）：
   - `scan_prefix("account:")`：原始 value 為 UTF-8 JSON 位元組，先驗證為 `AccountData` 後匯出 `accounts.jsonl`。
   - `scan_prefix("entity:")`：原始 value 為 UTF-8 JSON 位元組，先驗證為 `EntityData` 後匯出 `entities.jsonl`。
   - `scan_prefix("quest:player:")`：原始 value 為 `bincode` 二進位位元組，先以 `bincode::deserialize::<QuestPlayerData>(&val)` 還原，再序列化為 JSON 匯出 `quests.jsonl`。

2. **於當前主分支匯入 `ardor.sqlite`**
   透過當前版本的公開持久化 API 開啟 `let storage = PersistenceStorage::open(&StorageConfig::new("database/ardor_data.db"))?;` 後寫入（自動套用外鍵、WAL 事務與 schema）：
   - **帳號與角色（無損遷移）**：反序列化 `AccountData` 後呼叫 `storage.account_store().update_account(&account)`（已實作 `INSERT ... ON CONFLICT DO UPDATE` 與事務化 `characters` 重建），可完整保留既有 `password_hash`、`status`、`access_level` 及含軟刪除狀態的角色清單；僅新建帳號才使用 `create_account(...)` / `create_character(...)`。
   - **實體與組件**：反序列化 `EntityData` 後呼叫 `storage.entity_store().save_entities_data(&entities)`，於單筆 WAL 事務原子寫入 `entities` 與 `entity_components`。
   - **任務進度與統計**：反序列化 `QuestPlayerData` 後組裝 `HashMap<u32, QuestPlayerData>`，呼叫 `storage.quest_store()?.save_players_data(&map).await`。
   - **落盤確保（重要）**：匯入程式結束前務必呼叫 `storage.flush_sync()?`（或在 async 內呼叫 `storage.flush().await?`），確保背景寫入執行緒完成 WAL checkpoint 後再行檢查。

3. **驗證與收尾**
   ```bash
   # 確認 SQLite 資料表筆數與健康檢查
   sqlite3 database/ardor_data.db/ardor.sqlite \
     "SELECT (SELECT COUNT(*) FROM accounts) AS accounts, \
             (SELECT COUNT(*) FROM entities) AS entities, \
             (SELECT COUNT(*) FROM quest_players) AS quest_players;"

   # 確認無誤後移除暫存 worktree 與封存舊 Sled 目錄
   git worktree remove ../ardor-sled-export
   ```
