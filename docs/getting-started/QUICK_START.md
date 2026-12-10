# 快速開始（Quick Start）

> 對象：想在本地編譯、啟動並連入 ArdorUO 伺服器的人。
> 伺服器為 Rust 2024 專案（Bevy ECS ＋ Tokio ＋ SQLite WAL ＋ Rhai 腳本），用戶端對標 ClassicUO `7.0.102.3`。

## 0. 前置需求

- **Rust 工具鏈**（Rust 2024 edition，建議透過 `rustup` 安裝最新 stable）。
- **遊戲資源包**：伺服器啟動時需載入 `data/` 下的 `.rpx` 統一資源包（`world-map.rpx`、`physics-traits.rpx` 等）。
  資源包由 `ardor-converter` 子專案自經典 UO 用戶端檔案轉換產生，轉換架構見 [`../architecture/Ardor-UO 全局遊戲資源轉換解決方案.md`](<../architecture/Ardor-UO 全局遊戲資源轉換解決方案.md>)；若你已取得現成 `data/` 目錄，可直接跳到下一步。
- **用戶端**：ClassicUO（版本對標 `7.0.102.3`）。

## 1. 檢查設定

設定檔為 `ardor-uo-server/settings.toml`，首次啟動前建議確認：

```toml
[server]
host = "0.0.0.0"        # 監聽位址
port = 2593             # UO 預設埠
max_connections = 1000
tick_rate = 40          # ECS 每秒 Tick 數
timezone = 8            # UTC+8
auto_register = true    # 連線時自動建立新帳號

[database]
path = "database/ardor_data.db"   # 注意：這是「目錄」，實際 SQLite 主檔為其下 ardor.sqlite

[assets]
data_dir = "data"                 # .rpx 資源包目錄
```

各區段完整說明見 [`SETTINGS.md`](SETTINGS.md)。

## 2. 建置與啟動

```bash
# Debug 建置
cargo build

# Debug 啟動
cargo run --bin ardor-uo

# Release 啟動（預設監聽 0.0.0.0:2593）
./start_server.sh
```

啟動流程概要：載入 `settings.toml` 與資源 → 開啟 SQLite（WAL） → 建立 Tokio ↔ ECS 與 Rhai ↔ ECS 通道 → 初始化 `WorldManager` 與 Bevy ECS 並載入 `scripts/` → 以 40Hz Tick 開始接受連線；收到 `SIGINT`／`SIGTERM` 會依序停機並刷盤。

## 3. 建立帳號（擇一）

- `auto_register = true` 時，可直接以新帳號名稱登入，由伺服器自動建立。
- 或使用帳號管理工具：

```bash
# 建立／更新帳號（SQLite 後端）
cargo run --bin account_admin -- ./database/ardor_data.db <username> <password> [email]
```

## 4. 連線測試

用 ClassicUO 連入 `host:port` 的完整流程（含埠口占用檢查、Debug／Release 啟動差異）見 [`UO_CLIENT_TEST_GUIDE.md`](UO_CLIENT_TEST_GUIDE.md)。

## 5. 下一步

- 想調整伺服器行為 → [`SETTINGS.md`](SETTINGS.md)
- 想寫 Rhai 遊戲腳本 → [`../operations/script_development.md`](../operations/script_development.md)
- 想了解資料儲存與舊 Sled 遷移 → [`../architecture/PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)
- 想部署正式環境 → [`../operations/DEPLOYMENT.md`](../operations/DEPLOYMENT.md)
