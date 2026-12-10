# 設定說明（settings.toml）

> 本文只反映 `ardor-uo-server/settings.toml` 現況；新增設定區段時請同步更新本頁與總索引（維護原則第 2 條）。
> 範例中的 Token 皆為占位符——**請勿將真實 Token 提交至版本庫或寫進公開文件**。

設定檔位於 `ardor-uo-server/settings.toml`，目前共 6 個區段。

## `[server]` — 伺服器核心

| 鍵 | 預設 | 說明 |
|---|---|---|
| `host` | `"0.0.0.0"` | 監聽位址；僅供本機測試可改 `127.0.0.1` |
| `port` | `2593` | UO 標準埠 |
| `max_connections` | `1000` | 最大連線數 |
| `tick_rate` | `40` | ECS 每秒 Tick 數（Hz） |
| `name` | `"ArdorUO"` | 伺服器顯示名稱 |
| `timezone` | `8` | 伺服器時區（UTC+8），影響每日額度等以日為界的結算 |
| `auto_register` | `true` | 開放連線時以新帳號自動註冊；正式環境建議改為 `false` 並用 `account_admin` 管理帳號 |

## `[database]` — 儲存

| 鍵 | 預設 | 說明 |
|---|---|---|
| `path` | `"database/ardor_data.db"` | **目錄**；實際 SQLite 主檔為 `database/ardor_data.db/ardor.sqlite`，並搭配 `-wal`／`-shm` |

新舊儲存（Sled → SQLite WAL）遷移與舊檔處理見 [`../architecture/PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)。

## `[assets]` — 資源包

| 鍵 | 預設 | 說明 |
|---|---|---|
| `data_dir` | `"data"` | `.rpx` 統一資源包目錄 |
| `world_map` | `"world-map.rpx"` | 世界地圖資源 |
| `physics_traits` | `"physics-traits.rpx"` | 物理特性資源 |

資源包由 `ardor-converter` 產生，規格見 [`../architecture/Ardor-UO RPX 統一資源封裝規範 (v2026.4).md`](<../architecture/Ardor-UO RPX 統一資源封裝規範 (v2026.4).md>)。

## `[operations]` — 營運工具

| 鍵 | 預設 | 說明 |
|---|---|---|
| `backup_dir` | `"database/backups"` | 備份輸出目錄 |
| `audit_log_path` | `"database/audit/audit.jsonl"` | 遊戲端審計日誌（JSONL） |
| `backup_retention` | `14` | 備份保留份數 |
| `audit_queue_capacity` | `1024` | 審計寫入佇列容量 |

備份／審計／快照回檔的操作流程見 [`../operations/OPERATIONS.md`](../operations/OPERATIONS.md)。

## `[web_admin]` — Web 管理後台

| 鍵 | 範例 | 說明 |
|---|---|---|
| `enabled` | `true` | 是否啟用後台 HTTP 服務 |
| `bind_addr` | `"127.0.0.1:8080"` | 建議綁定 loopback；對外暴露前務必做好隔離 |
| `admin_token` | `<請填入強固隨機 Token>` | 管理權限 Token；亦可透過環境變數 `ARDOR_ADMIN_TOKEN` 提供。未設 Token 時無法通過認證 |
| `viewer_token` | （選填） | 低權限唯讀 Token：僅允許查詢，任何寫入一律回傳 403 |
| `cors_origins` | `[]` | 允許的 CORS 來源清單 |
| `static_dir` | `"web-admin/dist"` | 前端（Svelte 5 + TypeScript）建置產物目錄 |
| `audit_log_path` | `"database/audit/admin_audit.jsonl"` | 後台專屬審計日誌 |

部署與維運細節見 [`../operations/WEB_ADMIN.md`](../operations/WEB_ADMIN.md)。

## `[help]` — Help 內容分頁 fallback

SQLite 的 `announcements`／`server_notes` 資料表**無資料**時，採用本區段作為後備內容（HP-03）。子表以「鍵 = 內容」表示，鍵即顯示標題，排序依鍵（穩定）：

```toml
[help.announcements]
"維護公告" = "每週四 06:00 停機維護"

[help.server_notes]
"經驗倍率" = "2.0x"
```

Help 介面整體規格見 [`../architecture/Help 介面與自助回城完整規格.md`](<../architecture/Help 介面與自助回城完整規格.md>)。

## 安全提醒

1. `admin_token`／`viewer_token` 屬敏感設定：正式環境請以環境變數或部署機制注入，不要寫死在分享出去的設定檔中。
2. `auto_register = true` 僅適合開發與內部測試；公開服務請關閉。
3. 變更 `bind_addr` 對外開放前，先閱讀 [`../operations/WEB_ADMIN.md`](../operations/WEB_ADMIN.md) 的安全隔離說明。
