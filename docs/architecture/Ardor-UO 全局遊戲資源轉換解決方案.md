# Ardor-UO 全域性遊戲資源轉換解決方案

## 一、 資源轉換架構：`Ardor-Asset-Pipeline`

這套解決方案的核心是將破碎、異構的舊版資源（MUL/UOP）轉化為統一、連續、可記憶體對映的 **`.rpx` (Rust-Pak-X)** 格式。

### 1. 統一資源封裝結構 (`.rpx` Spec)

每個轉換後的 `.rpx` 檔案由三部分組成：

- **檔案頭 (Header)**：魔數、版本、資源型別（Map/Static/Cliloc/TileData）、壓縮演算法。

- **索引區 (Index Table)**：固定長度的偏移量表，支援 $O(1)$ 定址。

- **資料區 (Data Payloads)**：經過 Zstd 區塊壓縮的原始二進位制資料。

---

## 二、 最小粒度開發模組拆解

### 1. `MapConverter`: 空間索引重構

將地圖資料從「列優先」重排為「Z-Order 曲線」。

- **資料來源**：`map0.mul` (或 `.uop`)。

- **處理粒度**：以 8x8 Block 為單位進行重排。

- **輸出**：`map0.rpx`。

- **伺服器收益**：大幅提升範圍搜尋（AOI）和尋路（Pathfinding）的 CPU 快取命中率。

### 2. `StaticConverter`: 靜態物體聚合

將散落在 `statics0.mul` 和 `staidx0.mul` 中的資料整合。

- **處理邏輯**：讀取索引檔案，將每個 Block 內的所有靜態物體（如牆壁、樹木）打包在一起，存入 `statics0.rpx` 的對應 Chunk 中。

- **輸出**：`statics0.rpx`。

- **伺服器收益**：一次記憶體讀取即可獲取該座標所有物理阻擋資訊。

### 3. `AttributeConverter`: 屬性與標誌位合併

這是伺服器進行邏輯判定的核心。

- **資料來源**：`tiledata.mul`。

- **處理邏輯**：將 `Impassable`、`Surface`、`Window` 等標誌位與高度資料合併為一個緊湊的 `u32` 標籤。

- **輸出**：`attributes.rpx`。

### 4. `LangConverter`: 多語言索引化

解決 Cliloc 的亂碼與檢索效能。

- **資料來源**：`cliloc.enu`, `cliloc.cht` 等。

- **處理邏輯**：將原始編碼（Big5/GBK）轉碼為 UTF-8，並建立 ID 到偏移量的快速索引。

- **輸出**：`lang_cht.rpx`。

---

## 三、 全域性轉換工作流 (The Unified Workflow)

開發步驟如下：

### 步驟 A：實作 `AssetLoader` 元件

建立基礎的記憶體對映工具類。

- 使用 `memmap2` 掛載原始檔案。

- 實作一個通用的 `Reader` 介面，支援從 UOP 容器或 MUL 位元組流中提取資料。

### 步驟 B：構建 `Converter-CLI` 工具

這是一個獨立的 Rust 工具，執行命令如下：

Bash

```
./ardor-converter --input ./UO_Client_Folder --output ./Ardor_Server_Data --zstd-level 3
```

該工具會自動識別版本，按順序生成所有 `.rpx` 檔案。

### 步驟 C：伺服器元件封裝 (`assets/mod.rs`)

在伺服器程式碼中，將這些 `.rpx` 檔案封裝為一個單一的資源物件。

- **初始化**：啟動時對映所有 `.rpx`，啟動時間 < 100ms。

- **記憶體策略**：資料按需從磁碟換入記憶體，極大地節省小主機或樹莓派的 RAM。

---

## 四、 與 ClassicUO 的相容測試方案

1. **資料一致性檢查**：轉換後，使用 Rust 撰寫一個校驗工具，對比 `ClassicUO` 讀取的地圖 Z 值與 `Ardor-UO` 從 `.rpx` 中讀取的 Z 值是否完全一致。

2. **透明適配**：伺服器在 `network/codec` 中針對 ClassicUO 使用傳統 Huffman/Twofish 加密，但在內部邏輯處理時，資料完全來源於重構後的高效能資源包。

---

## 五、 補充至說明書的內容

此部分加入 **《Ardor-UO 重構方案說明書》第三階段**：

> **3.1 資源轉換策略 (RPX Pipeline)**
>
> - **全面性**：支援 Map、Statics、TileData、Cliloc 全方位轉換。
>
> - **高效能定址**：所有資原始檔均包含 $O(1)$ 偏移量索引表。
>
> - **零複製通訊**：伺服器與未來重構客戶端可共享完全一致的 `.rpx` 記憶體佈局，徹底消除序列化開銷。
