# ArdorUO

高效能《網路創世紀》（Ultima Online）服務端模擬器——以 Rust 重構，對標 ClassicUO `7.0.102.3`。

> **技術棧**：Rust 2024 · Bevy ECS · Tokio · SQLite（WAL）· Rhai 腳本 · Svelte 5 ＋ TypeScript（管理後台）

## 開發初衷（Why ArdorUO?）

我從 **1997 年**《網路創世紀》上市起就投入這個世界，最鍾愛的始終是 **1.26 穩定版**那個純粹的不列顛尼亞。多年來歷經各大伺服器的遊玩與自架服經營，看著熱愛的社群一次次被同一組問題磨損：

- 傳統服務端（C#／.NET 系）**記憶體需求龐大、資源佔用高**，小機器跑不動，在線人數卻始終有限；
- **世界存檔容易掉檔、回滾**，玩家的房屋、裝備與回憶一次次消失在伺服器重啟之間。

於是決心參考 ServUO 的成熟設計，**以 Rust 從底層重構服務端**：記憶體安全、低資源佔用、以 SQLite WAL 做可靠的增量存檔。從動念開發至今歷經 **3 年**持續打磨（後期借助 AI 工具加速了重構與實作進度），目前核心玩法與主要功能已基本完成，仍在持續補齊交易、技能與任務等閉環，希望為熱愛 UO 的玩家與開發者提供一個低資源消耗、高穩定度的開源選擇。

## 核心亮點

- **現代 Rust 架構**：Bevy ECS 世界模擬（40Hz Tick）＋ Tokio 非同步網路，層級隔離、禁止跨層污染。
- **真實世界資料**：`.rpx` 統一資源封裝（Zstd ＋ `memmap2` 零拷貝記憶體映射），支援 Map 0~5 地形、阻擋與步高。
- **協議完整對接**：Seed 握手（`0xEF`）、登入／自動註冊、創角選角、移動 AOI 同步；Twofish 加密＋ Huffman 壓縮通訊層。
- **可靠持久化**：SQLite WAL 帳號／角色／實體／任務與增量存檔，備份、審計日誌、快照與定向回檔 CLI 一應俱全。
- **Rhai 腳本熱重載**：六組宿主 API（Base／World／Entity／Item／Skill／Combat），道具、NPC 與任務邏輯免重啟調整。
- **遊戲內 GM 系統**：27 個指令、三級權限、0x6C 準星操作、全程稽核，求助單與 Web 後台共用。
- **Web 管理後台**：Svelte 5 ＋ TypeScript 前端，Token 認證（管理／唯讀分離）、系統監控與 Rhai 腳本線上管理。
- **NPC 行為**：Utility AI 與腳本化行為規則，支援熱重載調整。

## 系統架構

| 層 | 技術 | 職責 |
|---|---|---|
| 世界模擬 | Bevy ECS | 實體狀態、系統排程、AOI 空間索引、遊戲邏輯 Tick |
| 非同步網路 | Tokio | TCP 生命週期、ClassicUO 封包、Twofish／Huffman 編解碼 |
| 腳本擴充 | Rhai | 道具行為、NPC 互動、任務觸發、熱重載 |
| 靜態資源 | `.rpx`／Zstd／`memmap2` | 地圖、TileData、動畫索引與查詢表 |
| 持久化 | SQLite（WAL） | 帳號、角色、實體、增量存檔與營運資料 |
| 管理介面 | Svelte 5 ＋ TypeScript | Web 後台、審計、求助單 |

```text
ArdorUO/
├── ardor-uo-server/   # Rust 服務端主專案（單一 crate：ardor-uo）
├── ardor-converter/   # UO 經典資源 → .rpx 轉換器
└── docs/              # 全專案文件（見下方導覽）
```

## 快速開始

```bash
cd ardor-uo-server
cargo build
cargo run --bin ardor-uo        # 預設監聽 0.0.0.0:2593
```

以 ClassicUO（`7.0.102.3`）連入即可遊玩；完整流程（資源包轉換、設定、帳號與連線測試）見 **[docs/getting-started/QUICK_START.md](docs/getting-started/QUICK_START.md)**。

## 文件導覽

完整索引見 **[docs/README.md](docs/README.md)**，依角色快速入口：

| 你是誰 | 先看 |
|---|---|
| 想架設／遊玩 | [快速開始](docs/getting-started/QUICK_START.md) ・ [設定說明](docs/getting-started/SETTINGS.md) |
| 想了解架構 | [系統架構與設計](docs/README.md#architecture系統架構與設計) |
| 玩家／GM | [玩家功能指南](docs/gameplay/PLAYER_GUIDE.md) ・ [GM 指令手冊](docs/gameplay/GM_COMMANDS.md) |
| 維運／部署 | [部署指南](docs/operations/DEPLOYMENT.md) ・ [營運工具](docs/operations/OPERATIONS.md) |
| 想貢獻程式碼 | [開發與貢獻指南](docs/operations/CONTRIBUTING.md) |

## 授權與致謝

### GNU GPL-3.0

本專案採用 **GNU General Public License v3.0（GPL-3.0）** 授權（詳見根目錄 [`LICENSE`](LICENSE)）：

- 使用與散布本專案時，**必須保留原作者署名與版權聲明**；
- 任何分發或衍生作品**必須以相同條款（GPL-3.0）開源釋出**。

歡迎自由使用、學習、修改與架設。

### 致謝

- **[ServUO](https://github.com/ServUO/ServUO)** 及其社群——本專案的登入流程、封包結構與諸多設計皆以 ServUO 的成熟實作為參考起點。感謝二十年來 UO 模擬器社群的所有貢獻者。
- **[ClassicUO](https://github.com/ClassicUO/ClassicUO)**——現代化 UO 用戶端，本伺服器的連線對標對象。

### 免責聲明

本專案為**獨立開發之 UO 伺服器端模擬器，與 EA／Origin Systems 無任何隸屬或贊助關係**，僅供學習、技術研究與懷舊交流；Ultima Online 為其權利人之商標。本專案**不包含任何官方受版權保護之客戶端資源（`.mul`／`.uop`）**，玩家須自備合法取得的用戶端檔案，並透過 `ardor-converter` 自行轉換為 `.rpx` 資源包。
