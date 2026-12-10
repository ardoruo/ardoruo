# 開發與貢獻指南

> 本文為對外貢獻者的快速導覽；**完整開發憲法以 [`../../ardor-uo-server/AGENTS.md`](../../ardor-uo-server/AGENTS.md) 為準**，兩者不一致時一律以憲法為準。

## 1. 語言與溝通

- 一律使用**台灣繁體中文**互動；說明、回報與錯誤提示皆同。
- 程式碼註解維持既有繁體中文風格。
- Git 提交訊息採 Conventional Commits，單一提交對應明確任務。

## 2. 架構邊界（禁止跨層污染）

| 層 | 職責 | 禁令 |
|---|---|---|
| ECS 世界模擬（Bevy ECS） | 實體、系統排程、AOI、遊戲邏輯 Tick | 禁止阻塞式 I/O、禁止直接操作 Socket |
| 非同步網路（Tokio） | TCP 生命週期、封包、Twofish、Huffman | 與 ECS 只走有界通道，禁止持有／鎖定世界狀態 |
| 腳本（Rhai） | 道具、NPC、任務、熱重載 | 僅經註冊的宿主 API 互動，禁止暴露底層指標 |
| 靜態資源（`.rpx`／Zstd／memmap2） | 地圖、TileData、查詢表 | 禁止退回舊 block 假設 |
| 持久化（SQLite） | 帳號、角色、實體、增量存檔 | 禁止在非同步主執行緒／ECS Tick 中阻塞寫盤 |

## 3. 唯讀保護區（未經明確授權嚴禁修改）

- `src/core/rpx.rs`、`src/core/link_table.rs`
- `src/network/codec.rs`、`src/network/huffman_table.rs`（僅允許**新增**未實作的封包變體，禁止改動既有欄位偏移與型別寬度）

其他紀律：單輪任務只修改與目標直接相關的檔案，**禁止順便重構**無關檔案。

## 4. 分層驗證（L1→L4，由輕到重）

```bash
# L1 型別與語法快篩
cargo check --tests

# L2 針對性單元測試（針對受影響模組）
cargo test --lib <test_filter>

# L3 靜態品質檢查（功能段落收尾時）
cargo clippy --all-targets

# L4 全量回歸（提交前或跨層協議變更時）
cargo test --workspace
```

## 5. 文件同步義務

| 你改了什麼 | 需同步更新 |
|---|---|
| `#[rhai::export_module]` 函數 | [`api_reference.md`](api_reference.md) |
| `settings.toml` 區段 | [`../getting-started/SETTINGS.md`](../getting-started/SETTINGS.md) 與總索引 |
| GM 指令（`GM_COMMANDS` 規格表） | [`../gameplay/GM_COMMANDS.md`](../gameplay/GM_COMMANDS.md) |
| 歷史報告 | **不回頭修改**，改在現行文件補充（archive 僅供追溯） |

## 6. 授權

本專案以 **GNU GPL-3.0** 授權：提交貢獻即表示同意你的修改以相同條款（保留原作者署名與版權聲明）一併開源。

## 7. 想從哪裡開始？

- 寫 Rhai 遊戲腳本 → [`script_development.md`](script_development.md)＋[`api_reference.md`](api_reference.md)
- 了解儲存與資料遷移 → [`../architecture/PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)
- 測試體系 → `ardor-uo-server/tests/{unit,integration,performance,benchmarks}/README.md`
