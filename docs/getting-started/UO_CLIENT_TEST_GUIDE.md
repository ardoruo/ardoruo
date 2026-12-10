# UO 客戶端連線測試指南

本指南用於以 ClassicUO 連線目前版本的 ArdorUO，驗證 Seed 握手、登入、選角、進入世界與移動同步。

> 本文件已依現行 SQLite WAL、40Hz ECS Tick、熱重載與有界通道架構更新。舊版 `Sled`、20 FPS、`test_login` / `test_network_connection` 等指令均已移除。

---

## 1. 目前伺服器狀態

| 項目 | 值 |
|---|---|
| 監聽位址 | `0.0.0.0:2593`（本機 `127.0.0.1:2593`） |
| 伺服器名稱 | `ArdorUO` |
| 時區 | `+8` |
| 最大連線 | 1000 |
| ECS Tick | 40Hz（25ms） |
| 持久化 | SQLite WAL（`database/ardor_data.db/ardor.sqlite`） |
| 自動註冊 | `settings.toml` 的 `auto_register = true` |
| 腳本 | Rhai，啟動載入＋檔案監視熱重載 |

已接通的流程：

- `0xEF` Seed 握手（支援 21 bytes 與傳統 4 bytes 變體）。
- `0x80` 登入／自動註冊，回應 `0xBD` VersionOk 或 `0x82` LoginRejection。
- `0xA8` 伺服器列表、`0xA0` 選擇伺服器、`0xA9` 角色列表、`0xAC` 城市列表與 `0xBF 0x08` 地圖索引。
- `0x00` / `0xF8` 創角、`0x5D` 選角。
- 進入世界、玩家實體 Spawn、`0x02` 移動與 `0x22` Ack／`0x21` Reject／`0x77`／`0x1D` 同步。
- 聊天與戰鬥血量同步封包。

---

## 2. 啟動伺服器

```bash
# 確認埠口未被占用
lsof -i :2593

# Debug 啟動
cargo run --bin ardor-uo

# 或 Release 啟動
./start_server.sh
```

若需要自訂帳號：

```bash
cargo run --bin account_admin -- ./database/ardor_data.db testuser testpass test@example.com
```

`auto_register = true` 時，客戶端首次登入也可直接建立帳號。

---

## 3. ClassicUO 設定

1. 下載最新穩定版：<https://github.com/ClassicUO/ClassicUO/releases>
2. 伺服器位址填入 `127.0.0.1`，連接埠 `2593`。
3. 客戶端版本建議 `7.0.102.x`。
4. 若連線失敗，先確認未啟用會改寫封包的代理或加密外掛。

原版客戶端可修改 `login.cfg`：

```text
LoginServer=127.0.0.1,2593
```

---

## 4. 連線與登入流程

```text
Client → Server : 0xEF  Seed 請求
Server → Client : 0xEF  Seed 回應

Client → Server : 0x80  帳號／密碼
Server → Client : 0xBD  VersionOk（或 0x82 LoginRejection）

Client → Server : 0xBD  客戶端版本
Server → Client : 0xA8  伺服器列表

Client → Server : 0xA0  選擇伺服器
Server → Client : 0xA9  角色列表
Server → Client : 0xB9  特性設定
Server → Client : 0xBF 0x08 地圖索引（Map 0~5）
Server → Client : 0xAC  城市列表

Client → Server : 0x5D  選角（或 0x00 / 0xF8 創角）
Server → Client : 0x2D  NewCharacterCreated（0x00 / 0xF8 創角時）
Server → Client : 0xBD VersionOk、0xB9 Features、0xBC Season、0xBF 0x08、0x55 LoginComplete、0x1B MapLocation
Server → Client : 玩家實體與 AOI 同步封包
```

> 目前伺服器未使用 `0x8C` Relay 重定向，`0xA0` 後直接進入角色選擇。實際封包順序仍可能因 ClassicUO 版本與客戶端旗標而略有差異；請以伺服器日誌與客戶端除錯輸出為準。

---

## 5. 基礎連線檢查

### 5.1 TCP 與 Seed 握手

```bash
# 只確認 TCP 可連
nc -vz 127.0.0.1 2593

# 發送傳統 4-byte Seed 請求並觀察回應
printf '\xEF\x00\x00\x00\x00' | nc -w 2 127.0.0.1 2593 | xxd
```

預期回應開頭為 `EF`，後接伺服器 Seed。

### 5.2 伺服器日誌

```bash
RUST_LOG=ardor_uo=debug,tokio=debug cargo run --bin ardor-uo
```

應可看到：

- `🔥 ArdorUO 正在启动...`
- `📦 腳本熱重載監視器已啟動...`
- `🌍 世界管理器已啟動`
- 連線後的 Seed／登入／選角相關日誌

---

## 6. 常見問題

| 現象 | 檢查項目 |
|---|---|
| 連線被拒絕 | 伺服器是否啟動、`lsof -i :2593`、防火牆、`host = "0.0.0.0"` |
| Seed 有回應但登入失敗 | 帳號是否存在、`auto_register` 設定、密碼欄位是否為 30 bytes 固定長度 |
| 登入後沒有角色列表 | `database/ardor_data.db/ardor.sqlite` 是否可讀、`account_admin` 是否成功寫入 |
| 選角後卡住 | 地圖資源 `data/world-map.rpx`、`data/physics-traits.rpx` 是否存在；查看 ECS／Spawn 日誌 |
| 移動沒有同步 | 確認 `tick_rate = 40`、`0x02` 是否送入 `NetToEcsSender`、`0x77` / `0x1D` 是否送出 |
| 腳本沒有熱重載 | 副檔名需為 `.rhai` / `.rh`；查看是否有「腳本熱重載失敗」日誌 |
| SQLite 被鎖定 | 停止殘留 `ardor-uo` / `ops_admin` 程序，檢查 `database/ardor_data.db/` 的 `-wal` / `-shm` |

---

## 7. 協定除錯

```bash
# macOS 監看 loopback 流量
sudo tcpdump -i lo0 -n port 2593 -X

# 或使用 Wireshark
wireshark -f "tcp port 2593"
```

建議搭配 ClassicUO 的封包日誌與伺服器 `RUST_LOG=ardor_uo=trace` 對照。

---

## 8. 測試與驗證指令

```bash
# 網路與會話相關單元測試
cargo test --lib network::

# ECS 與移動
cargo test --lib core::ecs::

# 全量回歸
cargo test --workspace
```

---

## 9. 相關文件

- [`../README.md`](../README.md)：建置、設定與啟動
- [`OPERATIONS.md`](../operations/OPERATIONS.md)：備份與回檔
- [`PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)：SQLite 路徑與舊資料處理
