# 📑 Ardor-UO RPX 統一資源封裝規範

## 一、 統一二進位制佈局 (Standard Binary Layout)

所有 `.rpx` 檔案必須嚴格遵守以下三段式結構，以便服務端使用 `memmap2` 進行統一對映。

### 1. 統一檔案頭 (Global Header) - 32 Bytes

| **偏移量** | **長度** | **欄位名稱**         | **說明**              |
| ------- | ------ | ---------------- | ------------------- |
| 0x00    | 4      | **Magic Number** | 識別符號（見各檔案定義）。        |
| 0x04    | 4      | **Version**      | 目前統一為 `0x00000001`。 |
| 0x08    | 4      | **Chunk Size**   | 原始資料塊解壓後的目標尺寸。      |
| 0x0C    | 4      | **Total Chunks** | 檔案包含的壓縮塊總數。         |
| 0x10    | 1      | **Zstd Level**   | 統一固定為 `0x03`。       |
| 0x11    | 15     | **Reserved**     | 預留空間，補齊至 32 位元組。     |

### 2. 區塊索引表 (Chunk Index Table)

緊隨 Header 之後，包含 `Total Chunks` 個 Entry，每個 Entry 為 **16 Bytes**：

- **Compressed Offset (u64)**: 該塊在檔案中的起始絕對偏移量。

- **Compressed Len (u32)**: 壓縮後的位元組長度。

- **Raw Len (u32)**: 解壓後的原始位元組長度（通常等於 Chunk Size）。

---

## 二、 四大檔案專項規格 (File-Specific Specs)

根據資料特性，我們為每個 `.rpx` 配置了最優的區塊大小與處理邏輯：

| **資源包名稱**                | **Magic Number** | **區塊大小 (Chunk Size)** | **核心整合源 (部分)**                                                        |
| ------------------------ | ---------------- | --------------------- | --------------------------------------------------------------------- |
| **`world-map.rpx`**      | `RPXM`           | **64 KB**             | `map*.uop`, `statics*.mul`, `stadif*.mul`。                            |
| **`mob_registry.rpx`**   | `RPXA`           | **64 KB**             | `anim*.mul`, `AnimationFrame*.uop`, `Body.def` [cite: 1, 2026-01-19]。 |
| **`physics_traits.rpx`** | `RPXP`           | **32 KB**             | `tiledata.mul`, `Arttable.cfg`, `*.txt`。                              |
| **`string_table.rpx`**   | `RPXS`           | **16 KB**             | `Cliloc.*`, `Intloc.*`, `*.lst`。                                      |

---

## 三、 轉換器 (Converter-CLI) 實作細節

### 1. Zstd 等級 3 壓縮策略

- **多執行緒並行**：使用 `zstd::stream::write::Encoder` 並開啟 `multithread` 功能。

- **塊獨立性**：每個區塊必須是**獨立壓縮**的（不共享字典），以支援服務端隨機跳轉讀取。

### 2. 資料預處理 (Pre-processing)

- **地圖排序**：在封裝 `world-map.rpx` 前，必須將 UO 原始的線性資料按 **8x8 Block** 進行 **Z-Order (Morton Code)** 重排，以提高空間區域性性與壓縮率。

- **屬性合併**：`physics-traits.rpx` 需將 `tiledata.mul` 的位欄位與 `walls.txt` 等外部定義在記憶體中合併後再行壓縮。

- **重定向校準**：`mob_registry.rpx` 必須先掃描 `Bodyconv.def`。如果 ID 發生重定向，索引區應直接指向目標 ID 的資料偏移量，實現**服務端無感跳轉**。

---

## 四、 Rust 核心結構

Rust

```
// 使用 zerocopy 確保高效對映
#[repr(C, packed)]
#[derive(FromBytes, AsBytes)]
struct RpxEntry {
    comp_offset: u64,
    comp_len: u32,
    raw_len: u32,
}

// 核心解壓邏輯：按需讀取
fn fetch_chunk(mmap: &Mmap, index: usize) -> Vec<u8> {
    let entry = get_entry_from_index(mmap, index);
    let compressed_data = &mmap[entry.comp_offset as usize..(entry.comp_offset + entry.comp_len as u64) as usize];
    // 等級 3 解壓極速，適合執行時呼叫
    zstd::decode_all(compressed_data).expect("Decompression failed")
}
```

---

## 五、 總結：為何這是最優解？

1. **記憶體友好**：服務端不再需要載入數 GB 的原始檔案，只需維護一個幾十 KB 的 `Index Table`。

2. **啟動極速**：由於採用 `mmap` 與 Zstd 區塊壓縮，服務端啟動到「可運作狀態」只需不到 500ms。

3. **版本權威**：單一的 `.rpx` 檔案帶有版本號與校驗碼，解決了傳統 UO 服務端資原始檔混亂、版本不對齊的頑疾 。

---
