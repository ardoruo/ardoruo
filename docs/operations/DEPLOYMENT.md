# 部署指南（正式環境）

> 對象：要長期對外或對社群運行 ArdorUO 的維運者。本地快速體驗請改看 [`../getting-started/QUICK_START.md`](../getting-started/QUICK_START.md)。

## 1. 版本建置

```bash
# 後端（Release）
cargo build --release

# Web 管理後台前端（產出 web-admin/dist，需 Node.js／npm）
cd web-admin
npm ci
npm run build
cd ..
```

## 2. 上線前設定檢查（`settings.toml`）

| 項目 | 建議 |
|---|---|
| `server.auto_register` | 改為 `false`，改用 `account_admin` 管理帳號 |
| `server.host`／`port` | 依網路拓撲調整（預設 `0.0.0.0:2593`） |
| `server.timezone` | 與營運時區一致（影響每日額度結算） |
| `web_admin.bind_addr` | 建議維持 loopback（`127.0.0.1:8080`） |
| `web_admin.admin_token` | 以環境變數 `ARDOR_ADMIN_TOKEN` 注入強固隨機值，勿寫死於設定檔 |
| `web_admin.viewer_token` | 需要唯讀查詢權限時才設定（寫入一律 403） |
| `web_admin.cors_origins` | 前端與後台同源部署可留空；獨立來源才填 |

完整鍵值說明見 [`../getting-started/SETTINGS.md`](../getting-started/SETTINGS.md)。

## 3. 資料與資源目錄

| 目錄 | 內容 |
|---|---|
| `data/` | `.rpx` 靜態資源包（地圖、TileData 等） |
| `database/ardor_data.db/` | SQLite 主檔 `ardor.sqlite` 與 `-wal`／`-shm` |
| `database/backups/` | 備份輸出（依 `[operations]` 設定） |
| `database/audit/` | 審計日誌（`audit.jsonl`、後台 `admin_audit.jsonl`） |
| `web-admin/dist/` | Web 後台前端建置產物 |

## 4. 帳號管理

```bash
# 建立／更新帳號（SQLite 後端）
cargo run --bin account_admin -- ./database/ardor_data.db <username> <password> [email]
```

## 5. 啟動與停止

```bash
# Release 啟動（預設監聽 0.0.0.0:2593）
./start_server.sh
```

- 伺服器收到 `SIGINT`／`SIGTERM` 會**依序**停止腳本監視器 → Tick 執行緒 → 刷盤 → 關閉 SQLite，可安全以系統服務管理器託管。
- Web 後台隨伺服器一同啟用（`[web_admin] enabled = true` 時）。

## 6. 對外暴露 Web 後台（選用）

- 僅在必要時對外，並以 **TLS 反向代理**（Nginx、Caddy 等）置於前端。
- 維運細節、認證與 API 端點見 [`WEB_ADMIN.md`](WEB_ADMIN.md)。

## 7. 日常維運

| 工作 | 工具／文件 |
|---|---|
| 備份、審計日誌查驗、快照與定向回檔 | [`OPERATIONS.md`](OPERATIONS.md)（`ops_admin` CLI） |
| Web 後台管理面板 | [`WEB_ADMIN.md`](WEB_ADMIN.md) |
| 遊戲內 GM 操作 | [`../gameplay/GM_COMMANDS.md`](../gameplay/GM_COMMANDS.md) |

## 現況提醒

依目前功能狀態：交易、掉落、部分管理事件**尚未自動寫入審計日誌**；完整交易／背包／技能／任務閉環仍在補齊中。對外開放前請先在內部環境完整測試，並確認備份排程已就位。
