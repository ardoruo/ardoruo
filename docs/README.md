# ArdorUO 文件總索引

> 本索引對應「目標 `docs/` 架構」，歸類經確認後已於 2026-12-10 執行搬移與重複檔整併。
> `docs/archive/` 內文件維持歷史原狀，不回頭改寫；現行文件以程式碼與 `settings.toml` 實況為準。
> 開源公開索引不含：內部提示詞、個人除錯紀錄與本機私密路徑（詳見各節註記）。
> `vendor/`（第三方套件內建文件）與 `.agents/`、`.magpie/`、`.opencode/`、`.sisyphus/`、`skills/` 等代理工具內部設定，不屬專案文件，不列入索引。

---

## 角色導覽

| 你是誰 | 先看哪裡 |
|---|---|
| 想編譯、架設或連線體驗伺服器 | [getting-started／快速開始與設定](#getting-started快速開始與設定) |
| 想了解系統設計（架構、儲存、通訊、腳本、AI、管理後台） | [architecture／系統架構與設計](#architecture系統架構與設計) |
| GM、世界策劃、玩法設計 | [gameplay／玩法、GM 與世界內容](#gameplay玩法-gm-與世界內容) |
| 部署維運、測試、程式碼貢獻 | [operations／部署維運與開發貢獻](#operations部署維運與開發貢獻) |
| 追溯歷史決策、任務拆解與進度 | [archive／歷史歸檔](#archive歷史歸檔) |

## 目錄架構

| 目錄 | 內容定位 | 文件數 |
|---|---|---|
| [`getting-started/`](getting-started/) | 快速開始、設定說明 | 3 |
| [`architecture/`](architecture/) | 系統架構、儲存／腳本／AI 設計、管理後台與介面 | 16 |
| [`gameplay/`](gameplay/) | 玩家功能指南、GM 指令手冊、世界內容參考 | 11 |
| [`operations/`](operations/) | 部署與維運、開發與貢獻指南 | 6 |
| [`archive/`](archive/) | 階段性草案、任務拆解、歷史進度紀錄 | 13＋2 未列 |

---

## getting-started／快速開始與設定

| 文件 | 主題與用途 |
|---|---|
| [`QUICK_START.md`](getting-started/QUICK_START.md) | 快速開始：前置需求、設定檢查、建置啟動、帳號建立與連線 |
| [`SETTINGS.md`](getting-started/SETTINGS.md) | `settings.toml` 全區段設定說明（server／database／assets／operations／web_admin／help） |
| [`UO_CLIENT_TEST_GUIDE.md`](getting-started/UO_CLIENT_TEST_GUIDE.md) | ClassicUO 客戶端連線測試流程（伺服器啟動、埠口確認） |
| [`../ardor-uo-server/README.md`](../ardor-uo-server/README.md)（保留原地） | 專案簡介、核心技術棧、模組結構、建置與啟動——伺服器 crate 門面 |

## architecture／系統架構與設計

### 總體架構與資源封裝

| 文件 | 主題與用途 |
|---|---|
| [`Ardor-UO 重構方案說明書.md`](<architecture/Ardor-UO 重構方案說明書.md>) | 核心技術棧、目錄架構與最小粒度模組設計（部分內容較舊，以程式碼為準） |
| [`Ardor-UO RPX 統一資源封裝規範 (v2026.4).md`](<architecture/Ardor-UO RPX 統一資源封裝規範 (v2026.4).md>) | `.rpx` 統一二進制封裝規格（唯讀保護區對應規範） |
| [`Ardor-UO 資源包兼容性補充方案 (v2026.5).md`](<architecture/Ardor-UO 資源包兼容性補充方案 (v2026.5).md>) | 雙向相容層與核心鏈結表規格 |
| [`Ardor-UO 服務端資源整合規格說明書.md`](<architecture/Ardor-UO 服務端資源整合規格說明書.md>) | 多源資源包整合路徑與處置原則（Sled Metadata 段落已捨棄） |
| [`Ardor-UO 全局遊戲資源轉換解決方案.md`](<architecture/Ardor-UO 全局遊戲資源轉換解決方案.md>) | `Ardor-Asset-Pipeline` 全局資源轉換架構（對應子專案 `ardor-converter`） |
| [`配置類文件的轉換.md`](<architecture/配置類文件的轉換.md>) | CFG／TXT／XML／音訊轉換與資源包映射總表 |

### 通訊層

| 文件 | 主題與用途 |
|---|---|
| [`Ardor-UO 通訊層：Huffman 壓縮與加密整合方案.md`](<architecture/Ardor-UO 通訊層：Huffman 壓縮與加密整合方案.md>) | 位元流處理、Huffman 轉換表、動態種子加密（以實際程式碼為準） |
| [`Ardor-UO 通訊層：封包封裝與緩衝區規範.md`](<architecture/Ardor-UO 通訊層：封包封裝與緩衝區規範.md>) | 封包映射（0x40／0x1A／0x77）與緩衝區池化規範 |

### 儲存

| 文件 | 主題與用途 |
|---|---|
| [`PERSISTENCE_SQLITE_MIGRATION.md`](architecture/PERSISTENCE_SQLITE_MIGRATION.md) | SQLite（WAL）遷移指南與舊 Sled 資料處理（現行儲存規範） |
| [`無人區域靜默 + SQLite 持久化 + 近距／傳送激活.md`](<architecture/無人區域靜默 + SQLite 持久化 + 近距／傳送激活.md>) | 無人區域靜默、持久化與近距／傳送激活設計 |

### AI 與腳本設計

| 文件 | 主題與用途 |
|---|---|
| [`NPC行為智能化.md`](architecture/NPC行為智能化.md) | Utility AI／行為樹／GOAP／SLM 規劃與 AOI 感知優化 |

### 管理後台與介面

| 文件 | 主題與用途 |
|---|---|
| [`Web 管理後台.md`](<architecture/Web 管理後台.md>) | Web 管理後台分階段設計（後端 API 底座、安全隔離） |
| [`NPC怪物等後臺設置.md`](architecture/NPC怪物等後臺設置.md) | 位面→城鎮／地下城→NPC 多層級數量上限後台功能（含完成紀錄） |
| [`Help 介面與自助回城完整規格.md`](<architecture/Help 介面與自助回城完整規格.md>) | Help 介面版面結構與自助回城（Stuck／Return to Town）規格 |

## gameplay／玩法、GM 與世界內容

### 玩家與 GM 手冊

| 文件 | 主題與用途 |
|---|---|
| [`PLAYER_GUIDE.md`](gameplay/PLAYER_GUIDE.md) | 玩家功能指南：進入遊戲、移動、社交、Help 介面與各系統實作狀態 |
| [`GM_COMMANDS.md`](gameplay/GM_COMMANDS.md) | GM 指令手冊：27 個遊戲內指令、三級權限、準星機制與稽核 |

### 玩家與 GM 系統設計

| 文件 | 主題與用途 |
|---|---|
| [`遊戲內 GM.md`](<gameplay/遊戲內 GM.md>) | 遊戲內 GM 角色設計：權限分級、指令底座、稽核與 Web 後台共用介面 |
| [`獨立稅務與國庫財政系統.md`](<gameplay/獨立稅務與國庫財政系統.md>) | 全口徑扣稅、國庫動態調稅、退稅與個人稅務面板等玩法規則（內含任務拆解） |
| [`欠稅欠條.md`](gameplay/欠稅欠條.md) | 欠稅欠條複利滾存、自動劃扣與逾期強制清算拍賣機制 |
| [`戰鬥與生活職業經濟閉環最小粒度開發任務列表.md`](<gameplay/戰鬥與生活職業經濟閉環最小粒度開發任務列表.md>) | 戰鬥打寶掉落與生產經濟閉環設計與任務拆解 |

### 世界內容參考（策劃與 GM 用）

| 文件 | 主題與用途 |
|---|---|
| [`NPC.md`](gameplay/NPC.md) | 各位面城市商店 NPC 職能分布參考 |
| [`T2A怪物分布圖.md`](gameplay/T2A怪物分布圖.md) | 失落大陸（Lost Lands／T2A）怪物分布與代表據點 |
| [`各大位面地下城.md`](gameplay/各大位面地下城.md) | 各位面地下城名稱與座標定位（六分儀與平面座標） |
| [`各大位面怪物生成區.md`](gameplay/各大位面怪物生成區.md) | 地表／野外怪物生成區（Spawner）整理 |
| [`常見動物分布概況.md`](gameplay/常見動物分布概況.md) | 各位面常見動物／坐騎分布與生成表整理方式 |

## operations／部署維運與開發貢獻

### 維運與部署

| 文件 | 主題與用途 |
|---|---|
| [`OPERATIONS.md`](operations/OPERATIONS.md) | 備份、審計日誌、快照與定向回檔 |
| [`WEB_ADMIN.md`](operations/WEB_ADMIN.md) | Web 管理後台部署、認證與維運 |
| [`DEPLOYMENT.md`](operations/DEPLOYMENT.md) | 正式環境部署指南：Release 建置、上線前設定檢查、資料目錄與啟停 |

### 開發與貢獻指南

| 文件 | 主題與用途 |
|---|---|
| [`script_development.md`](operations/script_development.md) | Rhai 腳本開發指南：載入、熱重載、事件與除錯 |
| [`api_reference.md`](operations/api_reference.md) | Rhai API 參考：模組、函數與回傳語意 |
| [`CONTRIBUTING.md`](operations/CONTRIBUTING.md) | 開發與貢獻指南：語言規範、架構邊界、保護禁區、分層驗證與文件同步義務 |
| [`../ardor-uo-server/AGENTS.md`](../ardor-uo-server/AGENTS.md)（保留原地） | 專案開發憲法：技術棧邊界、唯讀保護區、分層驗證（貢獻前必讀） |
| [`../ardor-uo-server/SOP.md`](../ardor-uo-server/SOP.md)（保留原地） | 工作流記憶與路徑標記規範（內部開發流程參考） |

### 測試（保留原地：目錄本地說明）

| 文件 | 主題與用途 |
|---|---|
| [`../ardor-uo-server/tests/unit/README.md`](../ardor-uo-server/tests/unit/README.md)、[`integration`](../ardor-uo-server/tests/integration/README.md)、[`performance`](../ardor-uo-server/tests/performance/README.md)、[`benchmarks`](../ardor-uo-server/tests/benchmarks/README.md)、[`scripts`](../ardor-uo-server/tests/scripts/README.md) | 各測試目錄結構與執行方式 |

## archive／歷史歸檔

> 僅供追溯，不代表現行實作；**不要**把它們當作目前介面規格。

### 歷史進度與報告

| 文件 | 主題與用途 |
|---|---|
| [`ArdorUO 項目全面分析報告 0201.md`](<archive/ArdorUO 項目全面分析報告 0201.md>) | 專案全面分析報告（歷史快照） |
| [`ArdorUO 項目狀態總結.md`](<archive/ArdorUO 項目狀態總結.md>) | 專案狀態總結（歷史快照） |
| [`ArdorUO 项目进度分析总结.md`](<archive/ArdorUO 项目进度分析总结.md>) | 進度分析總結（歷史快照） |
| [`ArdorUO 任務系統修復 - 完成總結.md`](<archive/ArdorUO 任務系統修復 - 完成總結.md>) | 任務系統修復完成報告 |
| [`任務核心系統（已更新持久化）.md`](<archive/任務核心系統（已更新持久化）.md>) | 任務系統整合對話總結（含持久化進度） |
| [`Ardor-UO Sled 存儲架構規格書.md`](<archive/Ardor-UO Sled 存儲架構規格書.md>) | 舊 Sled 儲存設計（已被 SQLite WAL 取代，見 architecture/PERSISTENCE_SQLITE_MIGRATION.md） |

### 階段性草案與任務拆解

| 文件 | 主題與用途 |
|---|---|
| [`Ardor-UO服務器重構開發計劃.md`](<archive/Ardor-UO服務器重構開發計劃.md>) | 早期重構開發計劃（已由現行實作取代） |
| [`最小粒度防禦性開發方案.md`](<archive/最小粒度防禦性開發方案.md>) | 最小粒度防禦性開發方法論（階段性方案） |
| [`任务5：创建测试脚本验证新连接的 API.md`](<archive/任务5：创建测试脚本验证新连接的 API.md>) | 單一任務完成紀錄（碎片） |
| [`總開發路線圖.md`](<archive/總開發路線圖.md>) | 總開發路線圖草案（六大里程碑） |
| [`MISSING_SYSTEMS_ROADMAP.md`](archive/MISSING_SYSTEMS_ROADMAP.md) | 缺少系統與世界建構清單（階段性盤點；任務面進度以 `ardor-uo-server/MISSING_SYSTEMS_TASKS.md` 為準） |
| [`修改計劃.md`](<archive/修改計劃.md>) | 轉換器修改計劃（擬議執行清單） |
| [`開發方案-六階段實施計劃.md`](<archive/開發方案-六階段實施計劃.md>) | 轉換器六階段實施計劃 |

> 另有 2 份內部／除錯文件（`myopencode优化.md`、`安全修 Bug 提示詞.md`）一併移入 `archive/`，依紅線不列入公開清單。

## 保留原地：代理工作流活躍文件

以下文件性質屬「任務拆解／進度紀錄」，但因**已內建於代理工作流與工具鏈路徑**，搬移會破壞既有流程，故暫不搬入 `archive/`；待對應工作流退場後再移入。

| 文件 | 保留原因 |
|---|---|
| [`../ardor-uo-server/README.md`](../ardor-uo-server/README.md) | 伺服器 crate 門面（GitHub 根目錄渲染） |
| [`../ardor-uo-server/AGENTS.md`](../ardor-uo-server/AGENTS.md) | 開發憲法，代理與貢獻者預設由 crate 根目錄讀取 |
| [`../ardor-uo-server/SOP.md`](../ardor-uo-server/SOP.md) | 由 `init_sop_workspace.sh` 於固定路徑建置與讀取 |
| [`../ardor-uo-server/PROGRESS.md`](../ardor-uo-server/PROGRESS.md) | AGENTS.md 規定代理優先讀取的狀態與鎖定合約檔 |
| [`../ardor-uo-server/DEVELOPMENT_PROGRESS.md`](../ardor-uo-server/DEVELOPMENT_PROGRESS.md) | `.openidea/changelists.json`、README 與 `.sisyphus` 計畫引用 |
| [`../ardor-uo-server/AI_TASKS.md`](../ardor-uo-server/AI_TASKS.md) | NPC 智能任務進度表（PROGRESS.md 引用，活躍更新中） |
| [`../ardor-uo-server/GM_TASKS.md`](../ardor-uo-server/GM_TASKS.md) | GM 系統任務進度表（同上） |
| [`../ardor-uo-server/HELP_TASKS.md`](../ardor-uo-server/HELP_TASKS.md) | Help 任務進度表（PROGRESS.md 視為單一事實來源） |
| [`../ardor-uo-server/MISSING_SYSTEMS_TASKS.md`](../ardor-uo-server/MISSING_SYSTEMS_TASKS.md) | 缺少系統任務進度表（同上） |
| [`../ardor-uo-server/WEB_TASKS.md`](../ardor-uo-server/WEB_TASKS.md) | Web 後台任務進度表（同上） |
| [`../ardor-uo-server/WORLD_CONTENT_ROADMAP.md`](../ardor-uo-server/WORLD_CONTENT_ROADMAP.md) | 世界內容建構任務清單（活躍文件） |
| `tests/*/README.md` ×5 | 各測試目錄本地說明，隨目錄存在 |

## 維護原則與已知事項

1. **API 文件只反映程式碼**：新增或移除 `#[rhai::export_module]` 函數時，同步更新 `operations/api_reference.md`。
2. **設定文件只反映 `settings.toml`**：新增設定區段時同步更新本索引與 `operations/OPERATIONS.md`。
3. **歷史報告不回頭修改**：`archive/` 文件維持搬移時原狀；要補充現況請更新現行文件。現行文件中的引用已隨搬移更新（含本機私密路徑清除）。
4. **路徑與指令需可執行**：文件中的 `cargo` 指令應對應 `Cargo.toml` 現有 bin／test target。
5. **版本控制注意**：`ardor-uo-server/` 與 `ardor-converter/` 各自為獨立 git repo，本 `docs/` 位於兩者之外（不受 git 追蹤）。請在兩個 repo 內分別提交「文件已遷出」的變更，並視需要將本 `docs/` 納入版本控制。
6. `ardor-uo-server/docs/` 現僅存轉址說明（`README.md`）與資料檔 `servuo_spawner_id_mapping.tsv`；專案根 `Doc/` 僅餘非 Markdown 之資料／文字檔，皆未更動。
7. 唯讀保護區（`src/core/rpx.rs`、`src/core/link_table.rs`、`src/network/codec.rs`、`src/network/huffman_table.rs`）對應規格為上列 RPX／相容性／通訊層文件，內容以程式碼現況為準。
