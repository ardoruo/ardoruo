# 🛠️ Ardor-UO 資源包相容性補充方案

## 一、 核心設計哲學：內部極速，外部母語

- **服務端核心 (Internal Domain)**：使用 Z-Order 排序、ID 合併後的 `.rpx` 資料，用於物理、AI、戰鬥邏輯。

- **適配層 (Mapping Layer)**：一組靜態的 $O(1)$ 查詢表，負責將「核心結果」轉譯為「客戶端封包」。

- **通訊層 (Network Domain)**：僅負責傳送客戶端本地 `.mul` 能識別的原始資料。

---

## 二、 四大檔案的相容性處理細節

### 1. `world-map.rpx` (地圖與靜態物體)

- **相容挑戰**：客戶端要求線性 8x8 Block 順序（Packet 0x40），服務端內部是 Z-Order Chunk。

- **方案：靜態區塊地址表 (Static Block Address Table)**

  - 在轉換時，生成一個 `map_lookup.idx` 檔案。

  - **索引下標**：舊版 `Block_ID`。

  - **儲存內容**：`{ rpx_chunk_id: u32, internal_offset: u16 }`。

- **效果**：當客戶端請求 Block 100 時，網路模組直接查表，在 $O(1)$ 時間內精確從 `world-map.rpx` 的 Zstd 塊中取出資料，無需計算 Z-Order。

### 2. `mob_registry.rpx` (生物與動畫)

- **相容挑戰**：服務端整合了 `.def` 重定向（如 500 對映到 1000），但客戶端可能沒有對應補丁，傳送 1000 會導致客戶端隱形。

- **方案：原始 ID 回溯表 (Original ID Reversion Map)**

  - 在轉換時，保留一個 `id_revert.bin`。

  - **對映關係**：`Internal_Body_ID -> Original_Client_ID`。

- **效果**：服務端 AI 判斷「1000 號大龍」擊中了玩家，但傳送封包給客戶端時，查找回溯表，傳送「500 號生物出招」，確保客戶端顯示正常。

### 3. `physics-traits.rpx` (物體屬性)

- **相容挑戰**：`Arttable.cfg` 可能重新定義了 ItemID 的物理邏輯。

- **方案：屬性同步校驗表 (Trait Sync Table)**

  - 通常客戶端依靠自己的 `tiledata.mul` 進行視覺判定。

  - **處理原則**：服務端傳送的 ItemID 必須是客戶端當前版本的原始 ID。若服務端自定義了新物品，需在適配層將其對映為客戶端已有的「佔位 ID」（例如用 0x0EEF 代表自定義礦石）。

### 4. `string_table.rpx` (文本字典)

- **相容挑戰**：舊版客戶端使用特定編碼（如 CP950/CHT），服務端內部是 UTF-8。

- **方案：編碼轉換快照 (Encoding Transcode Layer)**

  - 在轉換時，將所有 `Cliloc` ID 與對應的原始編碼字串保留一個位元組偏移索引。

- **效果**：服務端日誌存 UTF-8，傳送給舊客戶端時，根據對映表直接傳送原始編碼的位元組流，避免客戶端出現亂碼。

---

## 三、 Rust 資料結構定義 (核心連結表)

結構體這些表將隨 `.rpx` 一起載入：

Rust

```
#[repr(C, packed)]
struct MapTranslationEntry {
    // 舊版線性 BlockID 為索引
    rpx_chunk_index: u32,   // 對應 RPX 內的哪一個 Zstd 塊
    offset_in_chunk: u16,    // 在該解壓塊內的偏移量
}

#[repr(C, packed)]
struct IdTranslationEntry {
    // 內部合併後的 ID 為索引
    original_client_id: u16, // 客戶端本地檔案能識別的 ID
    client_type_flags: u8,   // 標識該 ID 是生物、物品還是容器
}
```

---

## 四、 效能優缺點分析 (供架構參考)

### ✅ 方案優點

1. **零執行時運算**：將數學運算（如 Z-Order 換算）提前到「轉換階段」，服務端執行時只剩「查表」操作，這是效能的極致。

2. **版本熱隔離**：例如 7.0.0 和 7.0.102 兩個客戶端，只需載入不同的「連結表」，不需要改動核心 `.rpx`。

3. **程式碼純淨**：服務端主邏輯 `World::update()` 永遠只看新結構，只有 `Network::send_packet()` 需要看對映表。

### ❌ 方案缺點

1. **記憶體開銷**：地圖連結表約佔 4-8 MB 記憶體，生物對映表約佔幾百 KB。對於現代 32G/64G 記憶體的主機，這可以忽略不計。

2. **轉換負擔**：`Converter-CLI` 的邏輯會變得比較厚重，需處理複雜的雙向關聯。

---

## 五、 實作

> 「請實作 `Ardor-Asset-Converter`。在將原始 MUL/UOP 轉換為 RPX 資源時，必須同步生成一個 **『適配索引表 (Adapter Index)』**。
>
> 1. 對於地圖：建立『舊版 Linear Block ID』到『新版 Z-Order Chunk』的地址對映。
>
> 2. 對於生物：建立『內部 ID』到『原始 ID』的回溯表。
>
> 3. 這些適配表應使用 `bincode` 或直接匯出為原始二進位制陣列，以便服務端啟動時通過 `mmap` 掛載。
>
> 4. 最後，請寫一個 `LegacyPacketAssembler` 演示如何利用這些表將 RPX 資料封裝成 UO 標準的 0x40 封包。」

---
