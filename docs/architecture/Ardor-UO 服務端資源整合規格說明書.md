# 🛠️ Ardor-UO 服務端資源整合規格說明書

## 一、 整合原則：多源覆蓋與扁平化

服務端**不應**直接讀取以下清單中的原始檔案，而是由 `Converter-CLI` 執行以下邏輯：

1. **解包**：解開 `.uop` 與 `.myp` 容器，提取內部的壓縮資料塊 。

2. **覆蓋**：若同時存在 `.mul` 與 `.uop`（如 `map0LegacyMUL.uop` 與 `facet00.mul`），優先讀取 `.uop` 或 `patch.myp` 中的新資料 。

3. **編譯**：將文本類（`.txt`, `.cfg`, `.def`）與二進位制類（`.mul`, `.bin`）合併為 $O(1)$ 檢索的 `.rpx` 檔案 。

---

## 二、 核心資源包整合路徑

### 1. 地理空間包 (`world_map.rpx`)

負責服務端的碰撞判定、高度校驗與尋路。

- **整合來源**：

  - **地圖資料**：`map*LegacyMUL.uop`（優先）或 `facet*.mul` 。

  - **靜態索引**：`staidx*.mul` 。

  - **靜態實體**：`statics*.mul` 。

  - **補丁資料**：`stadif*.mul`, `stadifl*.mul`, `stadifi*.mul` 。

### 2. 物體物理屬性包 (`physics_traits.rpx`)

負責判定物體是否阻擋、是否為容器、是否可染色。

- **整合來源**：

  - **核心屬性**：`tiledata.mul` 。

  - **色板資料**：`hues.mul` 。

  - **對映定義**：`Arttable.cfg`, `art.def` 。

  - **物體行為**：`doors.txt`, `walls.txt`, `floors.txt`, `stairs.txt`, `roof.txt` 。

  - **特殊擴充套件**：`Blueprints.tbp` 。

### 3. 生物與動畫骨架包 (`mob_registry.rpx`)

負責服務端計算攻擊範圍 (Reach) 與生物體型。

- **整合來源**：

  - **動畫索引**：`anim*.idx`, `anim*.mul`, `AnimationFrame*.uop` 。

  - **重定向定義**：`Body.def`, `Bodyconv.def`, `Anim1.def` ~ `Anim2.def`, `Equipconv.def`, `Corpse.def` 。

  - **生物屬性**：`animdata.mul`, `animinfo.mul`, `mobtypes.txt` 。

  - **輔助二進位制**：`Anim256.bin`, `Anim1024.bin`, `Antx256.bin`, `Antx1024.bin` 。

### 4. 語義化與文本包 (`string_table.rpx`)

負責系統訊息傳送與物品名稱顯示。

- **整合來源**：

  - **多語言字典**：`Cliloc.cht`, `Cliloc.enu` 等 。

  - **介面文本**：`Intloc*.cht`, `Intloc*.enu` 。

  - **提示訊息**：`Tooltips.*`, `Tilehelp.*` 。

  - **過濾清單**：`Obscene.lst`, `Uobscene.lst` 。

---

## 三、 特殊檔案處置說明

- **房屋與多元件 (`multis.rpx`)**：整合 `multi.idx`, `multi.mul`, `MultiCollection.uop` 。這對服務端判定「屋內區域」至關重要。

- **技能與法術 (`Sled Metadata`)**：`skills.mul`, `Skills.idx`, `Skilname.*`, `skillgrp.mul` 。建議將這些資料在轉換後存入 **Sled** 資料庫，方便 Rhai 指令碼動態調整。

- **無視清單**：所有 `.exe`, `.dll`, `Music/`, `GDF/`, `patcher/` 以及影片檔案 。這些屬於客戶端展示層，服務端完全不需要。

---

## 四、 UO 客戶端清單

> 同目錄下這份 [filelist.txt](filelist.txt) 揭示了一個典型的「新舊混合」現代 UO 客戶端結構（包含早期 `.mul` 與後期 `.uop` / `.myp` 容器） 。

---

# 🛠️ Ardor-UO 資源整合技術規範補充說明一

## 1. 資源重構架構總覽

為了極致效能，服務端嚴禁在執行時解析文本或碎片化的 `.mul`。所有資源必須通過 `Converter-CLI` 執行「解包 -> 覆蓋 -> 合併 -> 索引」流程。

### 1.1 優先順序覆蓋法則 (Override Logic)

當多個來源包含相同資料時，按此順序覆蓋：

1. **動態補丁包**：`patch.myp`, `mft.myp`, `verdata.mul` (若存在)。

2. **新版 UOP 容器**：`*.uop` (如 `map0LegacyMUL.uop`)。

3. **基礎 MUL 檔案**：`*.mul` / `*.idx` (如 `facet00.mul`, `staidx0.mul`)。

---

## 2. 四大核心 `.rpx` 整合路徑

### A. 空間物理包 (`world_map.rpx`)

- **整合目標**：提供 $O(1)$ 的座標高度與碰撞判定。

- **關聯檔案**：

  - 地圖：`map*LegacyMUL.uop`, `facet*.mul`, `map*xLegacyMUL.uop`。

  - 靜態：`statics*.mul`, `staidx*.mul`, `staidx*x.mul`。

  - 差分補丁：`stadif*.mul`, `stadifl*.mul`, `stadifi*.mul`。

- **任務**：

  1. 解析 UOP 的雜湊索引，提取壓縮後的 `8x8` 資料塊。

  2. 將地圖塊與對應的靜態物體按 **Z-Order (Morton Code)** 重新排序，實現快取友好的空間存取。

### B. 生物與骨架註冊包 (`mob_registry.rpx`)

- **整合目標**：解析生物的真實物理邊界與動畫重定向。

- **關聯檔案**：

  - 索引與資料：`anim*.idx`, `anim*.mul`, `AnimationFrame*.uop`, `AnimationSequence.uop`。

  - 重定向定義：`Body.def`, `Bodyconv.def`, `Anim*.def`, `Equipconv.def`, `Corpse.def。

  - 物理邊界：`Anim256.bin`, `Anim1024.bin`, `Antx256.bin`, `Antx1024.bin`。

- **任務**：

  1. 建立以 `BodyID` 為索引的固定長度查詢表。

  2. **核心邏輯**：如果 `Bodyconv.def` 將 ID 500 指向 ID 1000，則在索引表中將 500 的偏移量直接指向 1000。

  3. 從 `.bin` 檔案中提取生物的 Frame 寬高與中心點座標，用於精確的戰鬥距離判定。

### C. 物體特徵屬性包 (`physics_traits.rpx`)

- **整合目標**：判定所有靜態與動態物品的物理規則。

- **關聯檔案**：

  - 基礎屬性：`tiledata.mul`, `animdata.mul`。

  - 行為清單：`doors.txt`, `walls.txt`, `floors.txt`, `stairs.txt`, `roof.txt`, `teleprts.txt`。

  - 對映擴充套件：`Arttable.cfg`, `Blueprints.tbp`, `art.def`, `hues.mul`。

- **任務**：

  1. 將所有 `.txt` 中的 ID 行為標籤（如 `IsDoor`, `IsStair`）合併進 `tiledata` 的 Bitfields 中。

  2. 將 `hues.mul` 的色板索引表附加在檔案末尾，供染色系統查詢。

### D. 語義化文本與字典包 (`string_table.rpx`)

- **整合目標**：實現多語言支援與語義化日誌。

- **關聯檔案**：

  - 核心字典：`Cliloc.cht`, `Cliloc.enu`, `string_dictionary.uop`。

  - 系統文本：`Intloc*.*`, `Tooltips.*`, `Tilehelp.*`, `Skilname.*`。

- **任務**：

  1. 將所有非 UTF-8 文本（如 CP950/CHT）統一轉碼。

  2. 建立 `u32 ID -> String Offset` 的快速索引區。

---

## 3. 邏輯轉存：從檔案到 Sled 資料庫

以下檔案包含隨時可能變動的規則，**不封裝進 RPX**，而是在首次啟動時注入 **Sled**：

- **技能系統**：`Skills.idx`, `skills.mul`, `skillgrp.mul`, `SKILL*.*`。

- **多元件建築**：`multi.idx`, `multi.mul`, `MultiCollection.uop`（轉換為扁平化的 `parent_id` 結構）。

- **AI 類別**：`mobtypes.txt`（直接轉化為 Rhai 指令碼的列舉值）。

---

# 📑 Ardor-UO 資源整合：核心實作技術白皮書

## 一、 `.uop` 容器解析：雜湊定址與流式解壓

`.uop`（如 `AnimationFrame*.uop`）是 EA 引入的自定義虛擬檔案系統 。它的核心挑戰在於**不依賴檔名**，而是使用 **64位路徑雜湊** 進行檢索。

### 1.1 核心資料結構 (Rust)

請要求 DeepSeek 實作以下 `zerocopy` 相容的結構體：

Rust

```
#[repr(C, packed)]
#[derive(AsBytes, FromBytes)]
struct UopHeader {
    magic: u32,        // 必須為 0x00504F55 ("UP O")
    version: u32,      // 通常為 5
    signature: u32,    // 雜湊校驗
    next_block: u64,   // 第一個目錄塊的偏移量
    max_files_per_block: u32,
    total_files: u32,
}

#[repr(C, packed)]
#[derive(AsBytes, FromBytes)]
struct UopEntry {
    offset: u64,       // 資料塊起始位置
    header_size: u32,  // 包頭長度
    compressed_size: u32,
    decompressed_size: u32,
    file_hash: u64,    // 關鍵：使用 CRC64 或 Adler-32 計算路徑雜湊
    flags: u16,        // 是否壓縮 (0x01 代表 Zlib)
}
```

### 1.2 執行邏輯

- **雜湊匹配**：對於動畫資源，雜湊路徑通常格式為 `build/animationframe/item_%08d.bin` 。

- **解壓縮**：使用 Rust 的 `flate2` 庫處理 Zlib 壓縮塊。

---

## 二、 `.bin` 骨架解析：物理邊界與攻擊距離

`Anim1024.bin` 等檔案儲存了生物每一幀的物理度量，這直接決定了服務端的 **LOS (視距)** 與 **碰撞判定。

### 2.1 資料結構定義

Rust

```
struct AnimFrameMetric {
    image_id: u32,
    center_x: i16,
    center_y: i16,
    width: u16,
    height: u16,
}

struct MobSkeleton {
    body_id: u32,
    frames: Vec<AnimFrameMetric>,
    bounding_box: (i16, i16, i16, i16), // 服務端碰撞盒子 (MinX, MinY, MaxX, MaxY)
}
```

### 2.2 整合流程

1. **合併對映**：從 `Bodyconv.def` 獲取對映關係（如 500 -> 1000）。

2. **提取物理量**：從對應的 `.bin` 中提取該 BodyID 的最大 `width` 與 `height`。

3. **封裝 RPX**：將這些物理引數存入 `mob_registry.rpx`，服務端啟動時直接 `mmap` 進記憶體。

---

## 三、 服務端「資料權重」過濾清單

為了確保系統純淨，請 DeepSeek 進行過濾：

| **資料層級**      | **檔案格式範例**                       | **處置方式**                  |
| ------------- | -------------------------------- | ------------------------- |
| **T0 (絕對核心)** | `.uop`, `.mul`, `.idx`, `.bin`   | **重構為 RPX**。決定物理規則與碰撞。    |
| **T1 (修正邏輯)** | `.def`, `.cfg`, `.txt`, `.lst`   | **覆蓋與合併**。修正 T0 的初始資料偏誤。  |
| **T2 (低頻背景)** | `Cliloc.*`, `hues.mul`           | **字串索引化**。僅在需要顯示名稱或染色時呼叫。 |
| **噪音 (拋棄)**   | `.exe`, `.dll`, `.bik`, `Music/` | **直接剔除**。節省服務端磁碟空間。       |

---

## 四、 進階實作

> 「Rust 元件 **`ArdorResourcePipeline`**。
>
> 1. 掃描 `AnimationFrame1.uop`，根據 `file_hash` 提取生物動畫資料。
>
> 2. 同時解析 `Anim1024.bin`，為每個生物 ID 計算出一個統一的 **BoundingBox (AABB)**。
>
> 3. 如果 `Bodyconv.def` 中存在對應的 ID 對映，則在生成的二進位制索引中執行 **指標重定向 (Pointer Redirection)**。
>
> 4. 最後將所有結果使用 `bincode` 序列化並寫入 `mob_registry.rpx`。」

---


